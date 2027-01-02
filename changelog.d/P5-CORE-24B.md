### Changed

- A table's and `--plain`'s footer now says how many of the rows the query matched it shows when `--limit` or a page left some out (`2 of 143 rows shown · …`), as `--json`'s `returned_count` and `total_count` do, `diff`'s too; only JSON said a list was cut. A whole list's footer is unchanged.
- A saved scan's footer gives its time in UTC with its `Z` (`saved scan 3f9a from 2026-12-23 05:27Z`); it dropped the `Z`, so the time read as local.
- `--since` and `--until` take a date in two forms and no other: `YYYY-MM-DD` alone, midnight in the local zone, or an RFC 3339 timestamp with its offset (`Z`, `z` or `±HH:MM`; `T`, `t` or a space before the time; at most nine fraction digits). Any other text is the `usage` error (exit 2); only a text in neither shape gets a hint, which shows both forms.
- The refusal of an age in `m` (`--older-than 30m`) and of a fraction (`0.5h`) says that an age is a whole number of `h`, `d`, `w` or `y`, the smallest unit an hour; the refusal of `m` advised a fraction of `h`, which is refused too.
- `top --help`, `by-type --help` and `stale --help` say what their rows add up to: `top --files` and `stale` list each hard link of a file at the file's full size, and by-type's classes hold no directory's own bytes. `top --help` says that its filters judge the row cut-through lists, not the directory it passed, that `--no-cut-through` judges each directory itself, and that `--exclude` leaves out a directory with everything in it. docs/limits.md says each at length.

### Fixed

- `--since 2026-12-23T09:00`, a time of day without an offset, was read as midnight of its day, and texts in neither of the two forms were taken (`20261223`, `+002026-12-23`, `2026-12-23T09:00Z`, an offset of `+24:00`): each is now refused, with a hint that shows the offset form.
- A date past the last instant duscope reads (`--until 9999-12-31`) was refused in the date library's words, a range of Unix seconds; the refusal now names the last instant, `9999-12-30T22:00:00Z`.
- The `scan_age` warning said a scan under an hour old was `0 h old`; it now gives minutes (`17 min old`), or `under a minute`.
- A `TZ` the system cannot read (`TZ=Nowhere/Bogus`) was reported as missing zoneinfo, with a hint to install tzdata; the `tz_unavailable` warning now names the value (`TZ="Nowhere/Bogus" names no zone the system can read`), and its hint says to check the zone's name, or to install tzdata if the system has no zoneinfo.
