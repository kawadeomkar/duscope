# diff

`diff` compares two saved scans of one tree under a path: the entries added, removed, and grown
or shrunk, largest change first, with the totals of what came and went and the net change.

## Sub-features

- `diff-rows` lists each change with `change` (`added`, `removed`, `grown`, `shrunk`) and its
  `delta_bytes`.
- `diff-totals` gives `diff.added_bytes`, `removed_bytes`, `net_bytes` and the counts, whatever
  the rows leave out.
- `diff-floor` hides rows under `--min-delta` (1 MiB by default).
- `diff-depth` compares folders whole below `--depth`.

## How to get to it (user POV)

- `duscope diff OLD NEW --json`, each an id prefix, `latest`, or an index file.
- Over MCP, `duscope_diff` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh`. The recipe changes the tree.

- **Old scan.** Run `"$V"/cli.sh "$ROOT" old -- "$BIN" scan "$TREE" --save --json`; keep its
  `scan.id` as `OLD`.
- **Change the tree.** `dd if=/dev/zero of="$TREE/notes.txt" bs=1024 count=96` (grows it from
  32 KiB to 96 KiB) and `rm "$TREE/archive.tar.gz"`.
- **New scan.** Run `"$V"/cli.sh "$ROOT" new -- "$BIN" scan "$TREE" --save --json`; keep its
  `scan.id` as `NEW`.
- **Rows past the floor.** Run `"$V"/cli.sh "$ROOT" diff -- "$BIN" diff "$OLD" "$NEW" --json`.
  Exit 0; `entries` holds `archive.tar.gz` alone, `change` `removed`, `delta_bytes` -49152:
  the 64 KiB growth is under the 1 MiB floor; `diff.removed_count` 1, `changed_count` 1.
- **Every row.** Run `"$V"/cli.sh "$ROOT" diff1k -- "$BIN" diff "$OLD" "$NEW" --min-delta 1K --json`.
  `entries` holds `notes.txt` (`change` `grown`) first, then `archive.tar.gz` (`removed`);
  `diff.net_bytes` is the new scan's `total_allocated_bytes` less the old one's.

## Gotchas

- Name both scans by id. The clock is pinned, so both print the same start; `latest` is the one
  saved last.
- APFS may give a rewritten file more blocks than its length: on macOS `notes.txt` was seen with
  `new_bytes` 131072 for 98304 bytes, and `net_bytes` follows. ext4 gives 98304. Assert `change`,
  the names and the sign of `delta_bytes`; take `net_bytes` from the two scans' totals.
- `diff` refuses two scans of different roots: exit 2, `error.code` `incompatible_scans`, its hint
  naming `--under` for a path both scans hold.
- Start the next recipe from a fresh run root: this one leaves the tree changed.
