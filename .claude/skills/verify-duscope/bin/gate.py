#!/usr/bin/python3 -I
"""gate.py: the one check every driver runs on a command line before it starts it.

    gate.py cli|view|mcp ROOT -- BIN [ARG ...]

Exits 0, silent, when the command may run in the run at ROOT; says why on stderr and exits 2 when
it may not. cli.sh runs it as a program; view-drive.py and mcp-drive.py load it and call check().

1. ROOT is a run root, as `env.sh root` takes one: a directory named verify-duscope.XXXXXX right
   in env.sh's temporary directory, whose marker names it.
2. The command starts with the duscope binary: an absolute path to an executable file named
   `duscope`. No `env NAME=VALUE` in front, no shell, no other program: the run's variables
   (`env.sh run`) are the command's whole environment, and the caller adds none.
3. Every path argument lies inside the run's tree, ROOT/work/tree, both as written (its `..` taken
   by the letter) and resolved whole (realpath: every link and every `..` followed). A command
   that cannot move or delete anything (cli.sh's, but for clean --yes) may name any path inside
   the run root instead, so `-o ROOT/tmp/map.svg` works. A path argument is an argument, or a
   flag's value (`--name=VALUE` too), that starts with `/`, `.` or `~`, holds a `/`, or names an
   entry of the command's working directory, ROOT/work; the values of --sql, --glob, --regex,
   --exclude, --from and --cursor are not paths. A short flag with its value attached (`-o/x`) is
   refused: give the value as an argument of its own.
4. By driver:
   - cli: a `clean` with --yes or --permanent takes only clean, --yes, --permanent, --json,
     --plain, --no-input, --skip-refused, -q, -v, --scan ID, --expect-bytes N, and paths strictly
     inside the tree (never the tree itself);
   - view: the verb is `view`, or `scan` with -i or --interactive, and the command names the tree
     or a path inside it;
   - mcp: the verb is `mcp`, and --roots gives one directory, the run's tree itself.
5. A command that can move or delete (clean --yes or --permanent; the viewer, whose mark pane
   moves items to the Trash; the server with --allow-delete) runs only once `env.sh debug ROOT BIN`
   passes: a debug build, the only kind that honours DUSCOPE_TEST_TRASH and so keeps the Trash to
   the run.

The order: first what the command line alone shows (the binary, the verb, the flags, which
arguments are paths, how many roots); then `env.sh debug`, which starts the binary to scan the
tree; and last the paths, resolved, so a tree changed during that scan is seen. Nothing checks
again after the driver starts the command: a tree changed in that gap, or while the command runs,
is not seen (SKILL.md, Known limits).
"""
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.realpath(__file__))
ENV_SH = os.path.join(HERE, "env.sh")
DRIVERS = {"cli": "cli.sh", "view": "view-drive.py", "mcp": "mcp-drive.py"}
# Flags whose value is a pattern, SQL, a handle or a cursor: never a path.
NOT_PATHS = {"--sql", "--glob", "--regex", "--exclude", "--from", "--cursor"}
# What a clean that acts may take besides its paths.
CLEAN_FLAGS = {"clean", "--yes", "--permanent", "--json", "--plain", "--no-input",
               "--skip-refused", "-q", "-v"}
CLEAN_VALUES = {"--scan", "--expect-bytes"}


class Refused(Exception):
    """The command may not run; the message says why."""


def run_root(root):
    """ROOT resolved, when env.sh takes it for a run root (`env.sh root`); else Refused."""
    p = subprocess.run([ENV_SH, "root", root], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                       universal_newlines=True)
    if p.returncode != 0:
        raise Refused(p.stderr.strip() or f"{root} is not a run root")
    return p.stdout.rstrip("\n")


def run_tree(root):
    """The run root, resolved, when env.sh takes ROOT for one, and its tree; else Refused."""
    root = run_root(root)
    return root, os.path.join(root, "work", "tree")


def within(path, limit, work, strict=False):
    """Whether PATH (taken from WORK when relative) lies inside LIMIT, both as written and
    resolved whole; with STRICT, LIMIT itself does not count."""
    full = os.path.join(work, path)
    for form in (os.path.normpath(full), os.path.realpath(full)):
        if form == limit:
            if strict:
                return False
        elif not form.startswith(limit + os.sep):
            return False
    return True


def same(path, limit, work):
    """Whether PATH (taken from WORK when relative) is LIMIT, both as written and resolved whole."""
    full = os.path.join(work, path)
    return os.path.normpath(full) == limit and os.path.realpath(full) == limit


def path_arguments(args, work):
    """The path arguments among ARGS (rule 3), as written."""
    found = []
    skip = False
    dashes = False
    for arg in args:
        if skip:
            skip = False
            continue
        if not dashes and arg == "--":
            dashes = True
            continue
        if not dashes and arg.startswith("-") and arg != "-":
            name, eq, value = arg.partition("=")
            if name in NOT_PATHS:
                skip = not eq
                continue
            if arg.startswith("--") and eq:
                arg = value
            elif "/" in arg:
                raise Refused(f"{arg}: give a flag's value as an argument of its own")
            else:
                continue
        if arg.startswith(("/", ".", "~")) or "/" in arg or os.path.lexists(os.path.join(work, arg)):
            found.append(arg)
    return found


def roots_given(args):
    """The values of --roots in ARGS: `--roots A [B ...]`, as often as it comes, and `--roots=A`."""
    roots = []
    taking = False
    for arg in args:
        if arg.startswith("--roots="):
            roots.append(arg[len("--roots="):])
            taking = False
        elif arg == "--roots":
            taking = True
        elif taking and not arg.startswith("-"):
            roots.append(arg)
        else:
            taking = False
    return roots


def debug_build(root, binary):
    """Whether BINARY is a debug build, which alone honours the Trash guard (`env.sh debug`)."""
    return subprocess.run([ENV_SH, "debug", root, binary], stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL).returncode == 0


def check(kind, root, cmd):
    """Raises Refused unless CMD may run in the run at ROOT through driver KIND (cli, view or
    mcp); returns the run root and its tree, resolved."""
    if kind not in DRIVERS:
        raise Refused(f"no driver {kind!r}: one of {', '.join(DRIVERS)}")
    root, tree = run_tree(root)
    work = os.path.dirname(tree)
    if not cmd:
        raise Refused("no command")
    binary, args = cmd[0], cmd[1:]
    if os.path.basename(binary) == "env" or "=" in binary:
        raise Refused(f"the command brings its own environment ({' '.join(cmd[:2])} …): the run's "
                      "variables are its whole environment; start it with the duscope binary")
    if not (os.path.isabs(binary) and os.path.basename(binary) == "duscope"
            and os.path.basename(os.path.realpath(binary)) == "duscope"
            and os.path.isfile(binary) and os.access(binary, os.X_OK)):
        raise Refused(f"{binary}: start the command with the duscope binary, by its absolute "
                      "path (doctor.sh prints it)")
    verb = args[0] if args else None
    paths = path_arguments(args, work)
    # What the command line alone shows: the verb, the flags, which arguments are paths.
    roots = None
    if kind == "cli":
        acts = "clean" in args and ("--yes" in args or "--permanent" in args)
        if acts:
            value = False
            for arg in args:
                if value:
                    value = False
                elif arg in CLEAN_VALUES:
                    value = True
                elif arg not in CLEAN_FLAGS and not arg.startswith("/"):
                    raise Refused(f"clean --yes or --permanent takes the run tree's absolute paths "
                                  f"and the flags gate.py lists, not {arg!r}")
            limit, strict = tree, True
            outside = (f"is not an item inside the run's tree ({tree}): clean --yes or "
                       "--permanent acts on items inside it alone")
        else:
            limit, strict = root, False
            outside = f"lies outside the run root ({root})"
    elif kind == "view":
        if not (verb == "view" or (verb == "scan" and {"-i", "--interactive"} & set(args))):
            raise Refused("the command must be the viewer: BIN view TREE …, or BIN scan -i TREE …")
        if not paths:
            raise Refused(f"name the run's tree, or a path inside it: BIN view {tree}")
        acts = True
        limit, strict = tree, False
        outside = f"lies outside the run's tree ({tree})"
    else:
        if verb != "mcp":
            raise Refused("the command must be the server: BIN mcp --roots TREE …")
        roots = roots_given(args)
        if len(roots) != 1:
            raise Refused(f"--roots must be the run's tree alone ({tree}), not {roots}")
        acts = "--allow-delete" in args
        limit, strict = tree, False
        outside = f"lies outside the run's tree ({tree})"
    # The debug check scans the tree; the paths are resolved after it, so a tree changed during
    # that scan (a directory swapped for a link out) is seen.
    if acts and not debug_build(root, binary):
        raise Refused(f"{binary} is not a debug build: this command can move items to the Trash, "
                      "and only a debug build keeps that to the run (DUSCOPE_TEST_TRASH)")
    if roots is not None and not same(roots[0], tree, work):
        raise Refused(f"--roots must be the run's tree alone ({tree}), not {roots}")
    for path in paths:
        if not within(path, limit, work, strict):
            raise Refused(f"{path} {outside}")
    return root, tree


def main():
    argv = sys.argv[1:]
    if len(argv) < 3 or argv[0] not in DRIVERS or argv[2] != "--":
        print("usage: gate.py cli|view|mcp ROOT -- BIN [ARG ...]", file=sys.stderr)
        sys.exit(2)
    try:
        check(argv[0], argv[1], argv[3:])
    except Refused as e:
        print(f"{DRIVERS[argv[0]]}: refused: {e}", file=sys.stderr)
        sys.exit(2)


if __name__ == "__main__":
    main()
