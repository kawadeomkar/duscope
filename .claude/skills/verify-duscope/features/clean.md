# clean

`clean` moves paths to the Trash. It always makes a plan first (each item, what it frees, whether
it is refused) and moves nothing until `--yes`, or a `yes` typed at a terminal. `--permanent`
deletes instead, checking each item is still what the plan saw just before it goes.

## Sub-features

- `clean-plan` prints the plan and moves nothing (exit 1, `confirmation_required`).
- `clean-yes` moves the plan's items to the Trash with `--yes`.
- `clean-refuse` refuses an item it must not move (a root, a mount, a firmlink, the home or the
  index directory and what holds either), and with it the whole call unless `--skip-refused`,
  which fails the same way when every item is refused.
- `clean-cwd` warns (`working_dir_in_plan`) when the plan takes the working directory along.
- `clean-expect` acts only if the plan frees within 1% of `--expect-bytes`.
- `clean-from` takes items by the handle `explain` gave (`--from HANDLE`).
- `clean-permanent` deletes instead of moving (`--permanent`).
- `clean-typed` asks for a typed `yes` at a terminal without `--yes`.

## How to get to it (user POV)

- `duscope clean PATH… --json` (the plan), then the same with `--yes`.
- In the viewer, `d` marks, `D` reviews and confirms (see [view](./view.md)).
- Over MCP, `duscope_delete`, only on a server started with `--allow-delete` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root, `BIN` from `doctor.sh` (a debug build: `doctor: debug build: yes`), and a
  saved scan: `"$V"/cli.sh "$ROOT" save -- "$BIN" scan "$TREE" --save --json`.
- Every `--yes` and `--permanent` goes through `cli.sh`, which refuses it unless the binary is
  a debug build and every path is an item inside `$TREE`, as written and resolved whole
  (`$TREE/..` and a link out of the tree are refused).

- **Plan.** Run `"$V"/cli.sh "$ROOT" clean-plan -- "$BIN" clean "$TREE/app/node_modules" --json`.
  Exit 1; `error.code` `confirmation_required`; `result.plan.items[0]` has `action` `trash`,
  `frees_bytes` 16384 on APFS (24576 on ext4), `regenerable_by` `npm install`, `outcome` null;
  `result.trashed_count` 0. `$TREE/app/node_modules` is still there.
- **Expect.** Add `--expect-bytes 1` to the plan: exit non-zero, `error.code`
  `expectation_mismatch`, nothing moved.
- **Move, macOS.** Run `"$V"/cli.sh "$ROOT" clean-yes -- "$BIN" clean "$TREE/app/node_modules" --yes --json`.
  Exit 1; `error.code` `trash_unavailable`, its message `the test environment moves nothing on
  the startup volume to the Trash`; `result.plan.items[0].outcome` `failed`; `trashed_count` 0;
  `$TREE/app/node_modules` is still there. That refusal is the end state on macOS: the guard
  keeps the account's real Trash out of the run.
- **Move, Linux.** The same command: exit 0; `ok` true, `result.trashed_count` 1,
  `items[0].outcome` `trashed`; `$TREE/app/node_modules` is gone, and the run's own Trash holds
  it: `$ROOT/xdg/data/Trash/files/node_modules` and `$ROOT/xdg/data/Trash/info/node_modules.trashinfo`
  (its `Path=` line names the item).
- **From a handle.** Take `result.handle` from `explain "$TREE/app/node_modules" --json` (see
  [explain](./explain.md)) and run the plan with `--from "$HANDLE"` in place of the path: the same
  item, `query.handle_count` 1. `cli.sh` refuses `--from` with `--yes`: act by path.
- **Refused.** Run the plan on the scan's root, `"$V"/cli.sh "$ROOT" clean-root -- "$BIN" clean "$TREE" --json`:
  exit non-zero, `error.code` `refused_path`; `result.plan.items[0]` has `action` `refused`,
  `reason` `root`; nothing moves. (`cli.sh` itself refuses the root with `--yes`.) Add
  `--skip-refused`: the same, since nothing is left to act on.
- **The home and the index directory.** With a saved scan of the run root
  (`scan "$ROOT" --save --json`), plan `"$ROOT/home"`, then `"$ROOT/index"`: exit 1,
  `refused_path`, `reason` `home`, then `index_dir`.
- **One file twice.** Plan `"$TREE/F" "$TREE/./F"` for a file `F` of the tree, and on macOS a
  name of it in another case: exit 2, `error.code` `usage`.
- **The working directory.** Plan a directory from inside it: `warnings` holds
  `working_dir_in_plan`, and the exit status is the plan's (1, `confirmation_required`).

## Gotchas

- **Never a release build with `--yes`.** The Trash guard (`DUSCOPE_TEST_TRASH=guard`, which
  `env.sh` sets) is honoured by a debug build alone. A release build ignores it and, on macOS,
  moves the item into the account's real Trash, whatever `HOME` says. `cli.sh` checks the build
  before any `--yes`; never call the binary around it.
- On macOS the guard refuses, it does not move: nothing of the startup volume reaches any Trash,
  and `ls ~/.Trash` is no proof (the system denies it to most processes). Prove the refusal by the
  envelope and the item still in place.
- The refusal's hint says to rerun with `--permanent`. Inside `$TREE`, through `cli.sh`, that
  deletes the item for good; never anywhere else.
- `clean` without `--yes` and off a terminal answers `confirmation_required` and moves nothing.
  `clean-typed` needs a terminal and a typed `yes`, which acts as `--yes` does: the skill does
  not drive it (`view-drive.py` runs the viewer alone); it stays to the PTY tests. What comes
  before the question is no answer; nor, on a terminal in its usual line mode, is a `yes` with
  another line right behind it.
- On Linux an item on another filesystem than `$ROOT/xdg/data` is refused by the guard too
  (`trash_unavailable`): the run root and its tree are on one filesystem, so this tree's items
  move.
- The plan reads the saved scan; a tree changed since then is planned as it is now and says so
  in `warnings` (`changed_since_scan`).
