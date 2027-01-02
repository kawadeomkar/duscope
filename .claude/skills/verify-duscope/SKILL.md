---
name: verify-duscope
description: Drive the real duscope binary the way a user or an agent does, and keep the proof. Its three surfaces are the verbs on a command line (their --json envelopes), the interactive viewer in an 80x24 pseudo-terminal, and `duscope mcp` over stdio (JSON-RPC, one call per tool). Every drive runs a debug build in a fresh run root with exactly the environment duscope's tests give a command (duscope-testkit's TestEnv), on a small tree it builds, and never touches the real home, the user's index or Trash. Use it to confirm a change works in the app, not only in tests; to check a verb, a key of the viewer or a tool end to end on macOS or Linux; or to collect evidence for a pull request. The feature map in features/ says how to reach each feature and what a user sees.
---

# Drive duscope as a user does

duscope's tests call the binary with fixed inputs and compare outputs. This skill drives the same
binary the way a person at a terminal or an agent over MCP does, one feature at a time, and keeps
what it saw: the command and its exit status, the envelope, the screens, the JSON-RPC exchange.
`features/README.md` is the map: read it, then the feature's file, which names its entry points,
the exact commands, and the end state to see on macOS and on Linux.

Every command below runs from the repository root, with `V=.claude/skills/verify-duscope/bin`.

## Safety: what a drive never does

- It never reads or writes the real home, the user's index directory or any tree outside its run
  root. Every command runs through the helpers, which clear the environment (`env -i`) and give
  it exactly the run's variables. Never run the binary bare. This covers the drive, not the
  build: `doctor.sh`'s `git status` takes the checkout's `.git/index.lock` for a moment, and
  cargo writes its target directory and rustc's temporary files in the caller's `$TMPDIR`.
- It drives a debug build. A debug build honours the test knobs: `DUSCOPE_TEST_NOW` (the clock)
  and `DUSCOPE_TEST_TRASH=guard` (the Trash guard). A release build ignores both, so its `clean
  --yes` moves the item into the account's real Trash on macOS, whatever `HOME` says. Driving a
  debug binary is not a test run: nothing here runs `cargo test`, least of all in release.
- `clean --yes`, the viewer's `D` and `duscope_delete` act only on items inside the run's tree,
  while nothing else changes the tree (see Known limits). `cli.sh`, `view-drive.py` and
  `mcp-drive.py` pass every command line through one gate, `gate.py`, before they start it, and
  a refused command never runs:
  - the command starts with the duscope binary, so no `env NAME=VALUE` comes in front: the
    run's variables are its whole environment;
  - every path argument, as written and resolved whole (every link and `..` followed), lies
    inside the run's tree; a command line that cannot move anything may name any path inside
    the run root (an `-o` file in `$ROOT/tmp`);
  - the viewer names the tree or a path inside it, and the server's `--roots` is the tree alone;
  - a command that can move or delete (`clean --yes` or `--permanent`, the viewer, whose `D`
    moves items, the server with `--allow-delete`) runs only once `env.sh debug` shows a debug
    build, and a `duscope_delete` that is not a dry run names only items inside the tree.

  The gate reads the command line first, then runs `env.sh debug` (a scan of the tree), and
  resolves the paths last, just before the driver starts the command.

  On macOS the guard refuses every move (nothing of the startup volume reaches any Trash); on
  Linux the item goes to the run's own `$XDG_DATA_HOME/Trash`. `--permanent` is never used
  outside the run root, even when a refusal's hint suggests it.
- `o` in the viewer starts the real file manager unless `DUSCOPE_TEST_OPENER` names a file;
  `view-drive.py` always sets it, to a file in the evidence directory.
- It never needs root, never mounts or makes a disk image. Features that need a mount, an image
  (an exFAT volume, an APFS image), another filesystem or another user are mapped with their
  Gotchas and left to the platform tests.
- One run root per drive. Two drives never share one, and a run root is never reused after
  cleanup, so two agents can drive side by side: nothing but the build is shared, and cargo
  builds one at a time.

## Launch

Build the debug binary once per checkout; the doctor does it (`cargo build --locked -p duscope`).
Keep one cargo target directory per working tree: two trees that share one overwrite each
other's binary, and a drive then runs code it did not mean to. When the session must build
through a wrapper (a lock, a job runner), name it in `VERIFY_DUSCOPE_CARGO`, for example
`VERIFY_DUSCOPE_CARGO="lockf -k /path/to/lock cargo"`.

Make a fresh run root for the drive, then run the doctor, which prints the binary to drive:

```sh
V=.claude/skills/verify-duscope/bin
ROOT=$("$V"/env.sh new)                 # or: "$V"/env.sh new EVIDENCE_DIR
BIN=$("$V"/doctor.sh "$ROOT")
TREE=$ROOT/work/tree
```

`env.sh new` makes a directory `verify-duscope.XXXXXX` in `$TMPDIR` (the system's temporary
directory when `$TMPDIR` lies inside a git checkout, as testkit does), with TestEnv's layout:
`home`, `xdg/{cache,config,config-dirs,data,data-dirs,runtime,state}`, `index` (0700), `tmp`,
`work`, and the tree `work/tree` (8 files, 7 directories; see the map's index). Its marker file
names the root; every helper takes a root only when it lies in that same temporary directory and
its marker names it, so run them all with the `$TMPDIR` that `env.sh new` saw. The evidence goes
to `ROOT.evidence` beside it, or to the directory given, which must lie outside the root.

The helpers need a POSIX shell and `/usr/bin/python3` (the standard library alone); nothing
else, jq included: the examples read an envelope with that Python.

There is no server to start: each driver starts the binary, drives it, and waits for it to end.

## Doctor

`doctor.sh ROOT` decides whether the run is worth driving. It changes nothing but the build, and
exits 1 at the first check that fails:

1. records `git rev-parse HEAD` and `git status --porcelain` (the binary's `--version` is the
   crate's version alone, so the commit is known only from here);
2. runs `cargo build --locked -p duscope` (with `VERIFY_DUSCOPE_CARGO`);
3. takes the binary from `cargo metadata`'s `target_directory`, under `debug/`, never a
   hard-coded `target/`, and checks its `--version` is the workspace's version;
4. checks it is a debug build (`env.sh debug`: a scan is dated `DUSCOPE_TEST_NOW`);
5. checks that under `env.sh run`, `/usr/bin/env` prints the run's variables, `PATH` and the
   pass-through names that are set (`LLVM_PROFILE_FILE`, `RUST_BACKTRACE`,
   `RUST_LIB_BACKTRACE`), and nothing else;
6. checks the run root: a run root as `env.sh root` takes one, the user's, mode 0700, every directory the
   variables name inside it, `index` and `xdg/runtime` 0700; it lists the index's files.

Its report goes to stderr and to `doctor.txt` in the evidence directory, the build's output to
`doctor.build.txt`. It ends `doctor: ok`.

## Drive

Pick the feature's file in `features/` and follow its recipe. Each recipe uses one of three
drivers, and each driver waits on stable handles, never on time or coordinates: fields of the
envelope, text on the screen, JSON-RPC ids.

A command line, through `cli.sh` (stdin from `/dev/null`; exits with the command's status):

```sh
"$V"/cli.sh "$ROOT" top -- "$BIN" top "$TREE" --json
/usr/bin/python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["entries"][0]["name"])' \
  "$("$V"/env.sh evidence "$ROOT")/top.stdout"                            # data
```

The viewer, through `view-drive.py`, in an 80x24 pseudo-terminal: each step waits for text,
presses a key, snaps the screen, or waits for the exit:

```sh
"$V"/view-drive.py "$ROOT" largest -s 'wait:treemap · ' -s key:3 -s 'wait:largest · ' \
  -s wait:big.bin -s snap:list -s key:q -s exit:0 -- "$BIN" view "$TREE"
```

The server, through `mcp-drive.py`: `initialize` (id 1), `tools/list` (id 2), then one
`tools/call` per `--call` (ids 3 on), each waited for by its id; `@TREE@` stands for the tree;
`--call-error TOOL ARGS CODE` expects a refusal with that error code:

```sh
"$V"/mcp-drive.py "$ROOT" summary --call duscope_summary '{"path":"@TREE@"}' \
  -- "$BIN" mcp --roots "$TREE"
```

`--roots` is always the run's tree, and the server's index is the run's own.

Prove a change by a second, read-only view of the end state (`scans --json` after a save, the item
still in place after a refusal, the run's Trash after a move on Linux), as each recipe says. A
command that is not in a recipe goes through the same driver, on the same tree.

## Evidence

Everything lands in the evidence directory (`"$V"/env.sh evidence "$ROOT"`), which cleanup keeps:

| From | Files |
|---|---|
| `doctor.sh` | `doctor.txt` (commit, status, binary, checks), `doctor.build.txt` |
| `cli.sh ROOT NAME` | `NAME.cmd.txt` (command, working directory, exit), `NAME.stdout`, `NAME.stderr.txt` |
| `view-drive.py ROOT NAME` | `NAME.transcript.txt` (each step and the screen after each wait, the terminal queries answered, the exit and the terminal's state), `NAME.final.txt`, `NAME.LABEL.screen.txt` per snap, `NAME.raw.txt` (the output, escapes visible, first 512 KiB), `NAME.opened.txt` (what `o` would have started) |
| `mcp-drive.py ROOT NAME` | `NAME.jsonl` (every message, each answer with the `matched_id` it answered), `NAME.summary.txt`, `NAME.stderr.txt` (the server's log) |

The files hold the run root's path; replace it with a placeholder before quoting one in public
text. Report each piece of evidence with its feature file and sub-feature ID, and report what was
not driven, with the reason, as the map's index says.

## Cleanup

After every drive, and after every failed try before the next:

```sh
"$V"/cleanup.sh "$ROOT"
```

It takes only a run root as `env.sh root` does (in env.sh's temporary directory, its marker
naming it). It stops the processes the drivers recorded in `ROOT/pids/` whose command line names
the run root (never a process found by its name), removes the run root with `rmtree.py` (any
depth, no link followed), checks the root is gone and the evidence is left, and prints
`Cleaned: run root … (N processes stopped); left: evidence … (N files)`. `rmtree.py` lists the
system's mounts first and removes nothing when one lies at or under the root. It reads the run's
Trash too, and removes nothing when an item there came from outside the tree (its `.trashinfo`
`Path=`), naming each: put those back first. It stops when a climb back up lands anywhere but the
directory it came down from, and it removes the marker last, so a removal refused or stopped part
way can run again once the cause is gone.

It leaves the build: the cargo target directory stays while the work it serves goes on, and goes
when that work is done. A drive on a remote machine or a job runner removes its job directory
after copying the evidence back. End the session's report with one line that covers all three:
`Cleaned: <run roots>, <job dirs>; left: <evidence dirs>, <target dir, and why>`.

## Helpers

All in `bin/`, executable; the shell ones are POSIX sh, the Python ones `/usr/bin/python3 -I`
with the standard library alone (no expect, no tmux), so they run on a bare macOS or Linux host.

| Helper | Invocation | What it does |
|---|---|---|
| `env.sh` | `env.sh new [EVIDENCE_DIR]` | makes a run root and its tree; prints the root |
| | `env.sh vars ROOT` | prints the run's variables, TestEnv's names and values, `DUSCOPE_TEST_NOW` read from `tests/fixtures/mktree/manifest.toml` |
| | `env.sh run ROOT CMD [ARG...]` | runs CMD in `ROOT/work` under `env -i` with those variables, `PATH` and the set pass-through names |
| | `env.sh root ROOT` | prints ROOT resolved when it is a run root; else says why, exit 2 |
| | `env.sh evidence ROOT` | prints the evidence directory |
| | `env.sh debug ROOT BIN` | exit 0 when BIN is a debug build |
| `doctor.sh` | `doctor.sh ROOT` | the checks above; prints the binary |
| `gate.py` | `gate.py cli\|view\|mcp ROOT -- BIN ARG...` | the gate the three drivers share: exit 0 when the command may run, else why and exit 2 |
| `cli.sh` | `cli.sh ROOT NAME -- BIN ARG...` | one command line, its proof kept |
| `view-drive.py` | `view-drive.py ROOT NAME [--cols 80] [--rows 24] [--timeout 30] -s STEP ... -- BIN view [ARG...]` | the viewer in a pseudo-terminal; steps `wait:`, `gone:`, `key:`, `type:`, `snap:`, `exit:` |
| `mcp-drive.py` | `mcp-drive.py ROOT NAME [--timeout 60] [--call TOOL ARGS_JSON] [--call-error TOOL ARGS_JSON CODE] ... -- BIN mcp --roots TREE [--allow-delete]` | the server over stdio |
| `cleanup.sh` | `cleanup.sh ROOT` | stops the run's processes, removes the root, keeps the evidence |
| `rmtree.py` | `rmtree.py ROOT` | removes a run root (refuses any other directory, a root with a mount in it, and one whose Trash holds an item from outside the tree) |

`duscope/tests/verify_skill.rs` holds the skill to the app: every verb the binary lists has a
feature file (or a line in `utilities.md`), every tool `duscope mcp --allow-delete` lists is named
in `mcp.md`, no file names a verb or tool that is gone, `env.sh` gives exactly TestEnv's
variables, values and directories, each driver refuses a path outside the tree, an `env` prefix
and (the server) other `--roots`, and `cleanup.sh` refuses a directory that is not a run root:
one right in `env.sh`'s temporary directory, named `verify-duscope.XXXXXX`, whose marker names it.
When a verb, a tool or a test variable changes, that test fails until the skill follows. Keep the recipes true with pstack's maintain-verification-skill
after a change to what a user sees.

## Known limits

- Never change the run's tree while a driver runs, and never let anything else do so. The gate
  resolves every path just before the driver starts the command; a directory swapped for a link
  out after that point sends the command where the link leads, and only the binary's own checks
  and the Trash guard stand there (the guard does not cover `--permanent`).

- The clock is pinned, so every scan of a run prints the same start; each one saved is recorded a
  nanosecond after the last, so "the newest scan" is the one saved last. An import and a scan
  given `--test-now` keep their own time: name a scan by its id once there are two.
- On macOS the Trash guard refuses every move, so a real move to the Trash is seen on Linux
  alone; on macOS the proof is the refusal and the item still in place.
- `clean`'s typed `yes` at a terminal is left to the PTY tests: the viewer driver runs the
  viewer alone.
- Features that need a mount, a disk image, another filesystem, another user or root (crossing
  volumes, firmlinks, exFAT and APFS images, read-only and network filesystems, permission errors
  on others' files) are described in their files' Gotchas and left to the platform tests.
