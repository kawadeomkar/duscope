# top

`top` lists the largest folders, or with `--files` the largest files, under a path, largest
first. It reads the newest saved scan that holds the path; where there is none it scans the path
first and saves the scan, so the next verb reads the same one.

## Sub-features

- `top-dirs` lists the largest folders below the path.
- `top-files` lists the largest files; a hard link already counted is flagged `uncharged`.
- `top-filters` narrows by `--min-size`, `--older-than`, `--glob`, `--exclude`, `--depth`.
- `top-pages` pages with `--limit` and `next_cursor` / `--cursor`.
- `top-autosave` scans and saves the path when no saved scan holds it.

## How to get to it (user POV)

- `duscope top PATH --json`, `duscope top PATH --files --json`.
- The viewer's `3 largest` tab (see [view](./view.md)).
- Over MCP, `duscope_top` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root, `BIN` from `doctor.sh`, no saved scan yet.

- **First call saves.** Run `"$V"/cli.sh "$ROOT" top-dirs -- "$BIN" top "$TREE" --json`. Exit 0;
  `scan.id` is set, `top-dirs.stderr.txt` ends with `saved as` and the id's first digits, and
  `entries[0].name` is `data`, then `src`; every entry's `kind` is `dir`.
- **Files.** Run `"$V"/cli.sh "$ROOT" top-files -- "$BIN" top "$TREE" --files --json`. Exit 0;
  `scan.id` is the same id; `entries[0].name` `big.bin` with `flags` `[]`, `entries[1].name`
  `big.again` with `flags` `["uncharged"]`, then `clip.mp4`, `main.rs`; `total_count` 8.
- **Filter.** Run `"$V"/cli.sh "$ROOT" top-min -- "$BIN" top "$TREE" --files --min-size 100K --json`.
  `entries` are `big.bin`, `big.again`, `clip.mp4`; `query.filters` holds `--min-size=102400`.
- **Page.** Run `"$V"/cli.sh "$ROOT" top-page1 -- "$BIN" top "$TREE" --files --limit 2 --json`.
  `returned_count` 2, `truncated` true, `next_cursor` set; run it again with
  `--cursor <next_cursor>` in place of nothing else: its first entry is `clip.mp4`.
- **Second view.** Run `"$V"/cli.sh "$ROOT" scans -- "$BIN" scans --json`: one saved scan, of
  `$TREE`.

## Gotchas

- `top-dirs` lists folders at any depth that rank, not only the root's children, and which rank
  depends on the folders' own blocks: macOS lists `data`, `src`, `left-pad` (depth 3, 16384),
  `twice` (0); Linux lists `data`, `src`, `app` (depth 1, 32768: on ext4 its two folders' blocks
  lift it past `left-pad`), `twice` (4096). Assert `data` then `src`.
- `twice/big.again` adds nothing to the folders' totals: the hard link's bytes are charged to
  `big.bin`, and `twice` weighs only its own block (0 on APFS, 4096 on ext4). Both platforms
  charged `big.bin` in every run seen; which link is charged follows the walk, so assert that
  exactly one of the two is `uncharged`.
- Folders' `allocated_bytes` differ between APFS and ext4 (a folder's own block); files' do not.
- The clock is pinned (`2037-01-01`), so `--older-than 180d` keeps every file the run made.
- After a second scan of the tree, "the newest" is the one saved last; pass `--scan ID` for the
  first.
