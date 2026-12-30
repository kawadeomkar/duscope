# scan

`scan` walks a tree and reports where its space goes: the totals, the volumes it crossed, and the
largest folders below the root. It saves nothing unless asked; with `--save` it writes an index
that every other verb can read again.

## Sub-features

- `scan-once` measures a tree without saving it (`scan.id` is null).
- `scan-save` saves the scan and gives its id; the index file appears in the index directory.
- `scan-reuse` answers from a saved scan younger than an age instead of walking again.
- `scan-treemap` draws the static treemap, on a terminal or with `--treemap always`.
- `scan-interactive` opens the viewer on the result (`scan -i`; see [view](./view.md)).
- `scan-default` runs `scan` when no verb is given (`duscope PATH`).

## How to get to it (user POV)

- `duscope scan PATH --json`, or `duscope PATH` (no verb).
- `duscope scan PATH --save` to keep it for the other verbs.
- `duscope scan PATH --treemap always` to draw the map off a terminal.
- `duscope scan -i PATH` in a terminal.
- Over MCP, `duscope_scan` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root (`ROOT`, `TREE`) and `BIN` from `doctor.sh`, as the index says.

- **Measure once.** Run `"$V"/cli.sh "$ROOT" scan-once -- "$BIN" scan "$TREE" --json`. Exit 0;
  `scan-once.stdout` has `ok` true, `scan.id` null, `scan.root` equal to `$TREE`,
  `scan.file_count` 8, `scan.dir_count` 7, `scan.started_at` `2037-01-01T00:00:00Z`, and
  `entries[0].name` `data` (the largest folder, depth 1). `$ROOT/index` stays empty.
- **Save.** Run `"$V"/cli.sh "$ROOT" scan-save -- "$BIN" scan "$TREE" --save --json`. Exit 0;
  `scan.id` is 12 hex digits, and `$ROOT/index/scans/<id>.db` exists.
- **Second view of the save.** Run `"$V"/cli.sh "$ROOT" scans -- "$BIN" scans --json`. Its
  `entries` hold one row whose `id` is the id above and whose `root` is `$TREE`.
- **Reuse.** Run `"$V"/cli.sh "$ROOT" scan-reuse -- "$BIN" scan "$TREE" --reuse 1d --json`.
  Exit 0; `scan.id` is the saved id, and the index holds no new file.
- **Static treemap.** Run `"$V"/cli.sh "$ROOT" scan-map -- "$BIN" scan "$TREE" --treemap always --no-color`.
  `scan-map.stdout` is the 80x24 map: a frame titled `data · ` and its size, holding `big.bin`
  and `clip.mp4` (see Gotchas for the size).
- **No verb.** Run `"$V"/cli.sh "$ROOT" bare -- "$BIN" "$TREE" --json`. The envelope is
  `scan-once`'s, `query.command` `scan`.

## Gotchas

- Without `--json` and off a terminal, `scan` prints tab-separated records and its footer
  (`… allocated · 8 files · 7 dirs …`) goes to stderr. Assert on the envelope.
- macOS: `scan.fs_type` is `apfs` and `scan.volumes[0].mount_point` `/System/Volumes/Data` for a
  run root under `/private/var/folders`. Linux: the filesystem and mount point that hold
  `$TMPDIR` (`ext4` and `/` on most hosts).
- Directories' own sizes differ by filesystem (APFS allocates nothing for these small ones, ext4
  4096 bytes each), so `total_allocated_bytes` and the folders' `allocated_bytes` differ between
  the two: the map's `data · 384K` on APFS is `data · 388K` on ext4, its own block counted. The
  files' sizes are the same on both (whole 4 KiB blocks of zeros). Assert on names, order and
  counts; compare bytes only of files.
- `scan.thread_count` is the machine's; leave it out of any comparison.
- The clock is pinned: every scan of the run starts at `2037-01-01T00:00:00Z`, so `--reuse` finds
  any saved scan of the path young enough, whichever it is. Name the one you mean with `--scan`.
- `scan -i` needs a terminal; through `cli.sh` it refuses with exit 2 (`stdout is not one`). Drive
  it with `view-drive.py`, as [view](./view.md) does.
