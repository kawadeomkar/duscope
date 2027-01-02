# caches

`caches` lists the regenerable caches under a path (node_modules, target, .venv, build caches,
…), largest first, each with the rule that matched it, what regenerates it and the project it
belongs to; `--by-project` gives one row a project instead.

## Sub-features

- `caches-list` lists each cache with `rule`, `regenerable_by`, `project_root` and `confirmed`.
- `caches-projects` groups them by project (`--by-project`).
- `caches-floor` hides caches under `--min-size` (10 MB by default).
- `caches-loose` adds caches whose project marker is missing (`--loose`).
- `caches-tag` recognises a `CACHEDIR.TAG` directory (`cachedir_tag`).

## How to get to it (user POV)

- `duscope caches PATH --json`, `duscope caches PATH --by-project --json`.
- Over MCP, `duscope_caches` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh`.

- **Default floor.** Run `"$V"/cli.sh "$ROOT" caches -- "$BIN" caches "$TREE" --json`. Exit 0;
  `entries` empty, `query.filters` `["--min-size=10485760"]`; `next` offers `--by-project`.
- **List.** Run `"$V"/cli.sh "$ROOT" caches1k -- "$BIN" caches "$TREE" --min-size 1K --json`.
  One entry: `name` `node_modules`, `rule` `node_modules`, `regenerable_by` `npm install`,
  `project_root` `$TREE/app`, `confirmed` true, `cachedir_tag` false, `allocated_bytes` 16384 on APFS (24576 on ext4).
- **By project.** Run `"$V"/cli.sh "$ROOT" caches-proj -- "$BIN" caches "$TREE" --by-project --min-size 1K --json`.
  One entry: `project_root` `$TREE/app`, `cache_count` 1, `caches` `[$TREE/app/node_modules]`.
- **Unconfirmed.** Remove the marker (`rm "$TREE/app/package.json"`), save a new scan
  (`"$V"/cli.sh "$ROOT" rescan-nomarker -- "$BIN" scan "$TREE" --save --json`), and run
  `caches … --min-size 1K --scan <its id> --json`: no entry; with `--loose` the cache is back,
  `confirmed` false. This changes the tree: start the next recipe from a fresh run root.

## Gotchas

- The 10 MB default hides everything in the run's tree; pass `--min-size 1K`.
- `confirmed` needs the project's marker (`package.json` beside `node_modules`); `[caches] extra`
  in the configuration file adds a user's own rules (`docs/rules.md`), and a fresh run root has
  no configuration file.
- A `CACHEDIR.TAG` is read (43 bytes, its signature) only in a directory the walk enters.
- The folder's `allocated_bytes` counts its own blocks on ext4 (16384 + 8192 for
  `node_modules` and `left-pad`); on APFS 16384. `apparent_bytes` differ the same way.
- After the second scan, name it with `--scan`, so that the proof says which scan it read; the
  newest is the one saved last.
