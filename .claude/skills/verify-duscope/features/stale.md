# stale

`stale` lists the large files under a path that have been neither modified nor changed (ctime)
for a long time, 10 MB and 180 days by default, largest first, so a user finds what nobody has
touched.

## Sub-features

- `stale-default` applies `--older-than 180d` and `--min-size 10M`.
- `stale-size` lowers or raises the size floor (`--min-size`).
- `stale-age` sets the age (`--older-than`, in h, d, w, y).
- `stale-atime` adds the access time with `--atime`, which implies `--attrs full`.
- `stale-pages` pages with `--limit` and `--cursor`.

## How to get to it (user POV)

- `duscope stale PATH --json`.
- Over MCP, `duscope_stale` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh`.

- **Default floor.** Run `"$V"/cli.sh "$ROOT" stale -- "$BIN" stale "$TREE" --json`. Exit 0;
  `entries` empty; `query.filters` `["--older-than=180d", "--min-size=10485760"]`: no file of the
  tree reaches 10 MB.
- **Lower floor.** Run `"$V"/cli.sh "$ROOT" stale100k -- "$BIN" stale "$TREE" --min-size 100K --json`.
  `entries[].name`: `big.bin`, `big.again` (flagged `uncharged`), `clip.mp4`; each `mtime` and
  `ctime` is today, before the run's clock less 180 days.
- **Younger than the age.** Run `"$V"/cli.sh "$ROOT" stale-young -- "$BIN" stale "$TREE" --min-size 100K --older-than 20y --json`.
  `entries` empty: today is not 20 years before 2037.

## Gotchas

- The run's clock is 2037-01-01, so every file the run made is ten years old: the default 180
  days keeps them all, and only the size floor narrows the list.
- `ctime` cannot be set back from a shell, so a file made during the run is never younger than
  the clock allows; a test that needs a young file moves the clock instead.
- `--atime` reads access times that only a scan with `--attrs full` records, so it passes over a
  saved `basic` scan and scans with them. A `basic` scan named with `--scan` is refused
  (`attrs_not_collected`), and `--attrs basic` beside `--atime` is a usage error. Without
  `--atime`, `atime` is null in the rows of a `basic` scan.
- `--atime` judges each file by how reads move access times on its volume
  (`scan.volumes[].atime_updates`). On macOS (`first_read`) it keeps a file only when its access
  time is earlier than its modification time, so a file given a later access time with
  `touch -a`, or equal times with `touch`, stays out, and an `atime_unreliable` warning names
  that rule. On Linux the tree's
  volume is usually `daily` (`relatime`), which warns only under `--older-than 2d`.
- Same on both platforms but `--atime`; only `pct_of_root` and totals differ with the folders'
  own blocks.
