# summary

`summary` gives a scan's totals under a path: bytes on disk and apparent, as du counts them,
files, folders, errors, the volumes the tree lies on, and the bytes no entry accounts for.

## Sub-features

- `summary-totals` gives `allocated_bytes`, `apparent_bytes`, `du_compatible_bytes`, the counts.
- `summary-volumes` lists each volume with its mount point, filesystem and free space.
- `summary-subpath` reads the totals of a folder below the scan's root.
- `summary-plain` prints the same as `key value` records with `--plain`.

## How to get to it (user POV)

- `duscope summary PATH --json`.
- Over MCP, `duscope_summary` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh`.

- **Totals.** Run `"$V"/cli.sh "$ROOT" summary -- "$BIN" summary "$TREE" --json`. Exit 0;
  `result.file_count` 8, `dir_count` 7, `error_count` 0; `result.du_compatible_bytes` equals
  `result.allocated_bytes`; `result.volumes` has one row, `entered` true; `started_at`
  `2037-01-01T00:00:00Z`.
- **A folder below the root.** Run `"$V"/cli.sh "$ROOT" summary-data -- "$BIN" summary "$TREE/data" --json`.
  `result.path` is `$TREE/data`, `file_count` 2, `allocated_bytes` 393216 on APFS; `scan.id` is
  the root's scan, not a new one.
- **Agrees with du.** `du -sk "$TREE"` (in KiB) times 1024 equals `result.du_compatible_bytes`.

## Gotchas

- macOS: `volumes[0].mount_point` `/System/Volumes/Data`, `fs_type` `apfs`. Linux: the mount
  holding `$TMPDIR`. `total_bytes` and `free_bytes` are the volume's and change between calls.
- `dataless_bytes` is 0 on both here; `unaccounted_bytes` is null (a scan of a whole volume
  fills it).
- On ext4 every folder adds its own 4 KiB block, so `allocated_bytes` is 7 blocks larger than on
  APFS for the same files.
- `du -sk` counts a hard link once, as duscope does; GNU and BSD `du` agree on this tree.
