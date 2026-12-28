# explain

`explain` gives the facts about one file or folder: its kind and sizes, the bytes deleting it
would free now (hard links and clones that keep the data elsewhere left out), the cache rule it
matches, whether git ignores it, and the evidence behind each fact. It reads the saved scan that
holds the path, or answers from a fresh look at the path where none does, and gives a `handle`
that `clean --from` and `duscope_delete` take.

## Sub-features

- `explain-file` explains a file: sizes, `nlink`, `links_outside_subtree`, `freeable_now_bytes`.
- `explain-cache` explains a cache folder: `regenerable_by`, `freeable_kind` `exact`.
- `explain-fresh` answers a path no saved scan holds from the path as it is now.
- `explain-handle` gives an opaque `handle` for `clean --from`.
- `explain-git` names the repository and whether git ignores the path (`git`).
- `explain-errors` lists the errors a saved scan met (`--errors ID`).

## How to get to it (user POV)

- `duscope explain PATH --json`.
- In the viewer, `i` on the selection (see [view](./view.md)).
- Over MCP, `duscope_explain` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root, `BIN` from `doctor.sh`, and a saved scan:
  `"$V"/cli.sh "$ROOT" save -- "$BIN" scan "$TREE" --save --json`.

- **A hard-linked file.** Run `"$V"/cli.sh "$ROOT" explain-big -- "$BIN" explain "$TREE/data/big.bin" --json`.
  Exit 0; `result.kind` `file`, `nlink` 2, `links_outside_subtree` 1, `freeable_now_bytes` 0,
  `freeable_kind` `lower_bound`, `confidence` `medium`; `result.evidence` names the saved scan
  and `hardlinks: links outside the path 1`; `result.handle` is a long opaque string.
- **A cache.** Run `"$V"/cli.sh "$ROOT" explain-cache -- "$BIN" explain "$TREE/app/node_modules" --json`.
  `result.kind` `dir`, `regenerable_by` `npm install`, `freeable_now_bytes` 16384 on APFS (24576 on ext4),
  `freeable_kind` `exact`, `confidence` `high`; `evidence` names the rule `node_modules`.
- **No saved scan.** In a second fresh run root, before any scan, run
  `"$V"/cli.sh "$ROOT2" explain-fresh -- "$BIN" explain "$TREE2/notes.txt" --json`. Exit 0;
  `result.evidence` is `["stat: no saved scan holds the path"]`, a `handle` is given, and
  `$ROOT2/index` holds no scan afterwards (only `handle.key`).
- **The handle.** Feed `result.handle` of `explain-cache` to clean's dry run (see
  [clean](./clean.md), `clean-from`).

## Gotchas

- macOS reports clones: `is_clone` false and `clone_members_outside` 0 for these files. Linux has
  no clone facts: both are null.
- `git` is null: the run root lies outside every repository (`env.sh new` refuses a `TMPDIR`
  inside one), so the facts never depend on the checkout the agent works in.
- `btime`, `mode`, `uid` and `gid` are null in a `basic` scan; `--attrs full` records them.
- A handle is valid for fifteen minutes and only while the path holds the same entry; never
  build one by hand.
- `freeable_now_bytes` of a folder counts its own blocks on ext4.
