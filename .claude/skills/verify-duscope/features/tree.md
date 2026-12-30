# tree

`tree` prints the tree under a path to a depth, each entry with its size, its share of the root
and its share of its parent, largest first within each folder. Like `top`, it reads the newest
saved scan that holds the path, or scans and saves one.

## Sub-features

- `tree-depth` shows the path and its entries down to `--depth` (2 by default).
- `tree-shares` gives each entry `pct_of_root` and `pct_of_parent`.
- `tree-sort` orders siblings by `--sort` (size by default).
- `tree-plain` prints one tab-separated record a line with `--plain`.

## How to get to it (user POV)

- `duscope tree PATH --json`, `duscope tree PATH --depth N`.
- The viewer's `2 list` tab shows the same folders a level at a time (see [view](./view.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh`.

- **Default depth.** Run `"$V"/cli.sh "$ROOT" tree -- "$BIN" tree "$TREE" --json`. Exit 0;
  `query.depth` 2; `entries[0]` is the root itself (`name` `tree`, `depth` 0, `pct_of_root`
  100.0); `entries[1].name` `data` (depth 1), followed by its files `big.bin` (depth 2,
  `pct_of_parent` 66.7) and `clip.mp4` (33.3), then `src`; no entry deeper than 2.
- **One level.** Run `"$V"/cli.sh "$ROOT" tree1 -- "$BIN" tree "$TREE" --depth 1 --json`. Every
  entry has `depth` 0 or 1; `data`, `src`, `archive.tar.gz`, `notes.txt`, `app`, `twice` are
  there.
- **Plain.** Run `"$V"/cli.sh "$ROOT" tree-plain -- "$BIN" tree "$TREE" --plain --header`. The
  first line names the fields; every other line has as many tab-separated fields.

## Gotchas

- `pct_of_parent` of `big.bin` is 66.7 on APFS, where `data` is its two files alone; on ext4
  `data` counts its own block too, and the shares move by a few tenths. Assert the order, and
  shares within a percent.
- `--depth` limits what is shown, never what was scanned.
- With `--limit` the tree is cut after that many entries (`truncated` true).
