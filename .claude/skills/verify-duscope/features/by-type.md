# by-type

`by-type` adds up the bytes under a path by kind of file (video, archives, code, …), largest
kind first, each with its count and its largest files, so a user sees what fills a tree.

## Sub-features

- `bytype-classes` groups the files into their classes, largest first.
- `bytype-examples` gives each class its largest files (`--examples N`).
- `bytype-links` counts a hard-linked file once.
- `bytype-extra` takes a user's own classes from the configuration (`[classes] extra`).

## How to get to it (user POV)

- `duscope by-type PATH --json`.
- The viewer's `4 types` tab (see [view](./view.md)).
- Over MCP, `duscope_by_type` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh`.

- **Classes.** Run `"$V"/cli.sh "$ROOT" by-type -- "$BIN" by-type "$TREE" --json`. Exit 0;
  `entries[].class` in order: `binaries` (`big.bin`, `file_count` 1), `media` (`clip.mp4`),
  `code` (`main.rs`, `index.js`, `file_count` 2), `archives` (`archive.tar.gz`), `docs`
  (`notes.txt`), `data` (`package.json`).
- **Links once.** In the same envelope, `binaries` has `allocated_bytes` 262144 and its
  `largest` names `big.bin` alone: the hard link `big.again` adds nothing.
- **Examples.** Run `"$V"/cli.sh "$ROOT" by-type1 -- "$BIN" by-type "$TREE" --examples 1 --json`.
  `code`'s `largest` holds `main.rs` alone.

## Gotchas

- The classes come from the file's extension and name (`docs/rules.md` in the source); a renamed
  file changes class, its content never does.
- The sizes of these files are the same on APFS and ext4; `pct_of_root` is not, since the root's
  total counts the folders' own blocks on ext4.
- A configuration file in `$ROOT/xdg/config/duscope/config.toml` changes the classes: a fresh
  run root has none.
