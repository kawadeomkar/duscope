### Changed

- An `--exclude`, `--exclude-from` or `[excludes]` pattern ending in `/` is a glob like every other pattern, its `/` a check that what it leaves out is a directory; it was matched as a gitignore line. `{a,b}` gives alternatives, a class is a glob's (`[[:digit:]]` names no class), a symbolic link is not a directory unless `--follow-symlinks` follows it to one, and a pattern no glob can be read from (`a\/`, `[abc/`, `[c-a]/`) fails with `usage` (exit 2), where it had left out nothing and said nothing. `--ignore-from` files keep gitignore's rules and its limits (at most 8 `**`, a line of at most 4,096 bytes, no `[:` that opens no named class), which no longer apply to exclude patterns.
- A scan an earlier duscope saved with a pattern ending in `/`, or with `--exclude-from`, read its patterns otherwise, so it is no longer taken for a scan of the same options: `scan --reuse` scans again, a list verb that may not scan finds no scan (`scan_not_found`), and `rescan` reads the whole tree (on macOS `rescan --incremental` fails with `not_available`). A scan saved now records the reading in its options (`exclude_dialect`).

### Fixed

- `scan --exclude '{build,dist}/'` left out neither `build` nor `dist`, and said nothing: it left out only a directory named `{build,dist}`. It now leaves out both directories, from `--exclude`, an `--exclude-from` file and the configuration's `[excludes]` alike.
- An `--exclude` value or an `[excludes]` pattern ending in `/` that held a line feed became more than one pattern, so that `zz/` followed by `!keep/` on a line of its own took back the `keep/` an `--ignore-from` file left out, and a first line without a `/` left out files as well. A line feed is now a byte of the one name the pattern matches.
- `--help` and the manual page said that `--exclude` and `--exclude-from` leave out directories; they leave out the files they match as well. They now say what a pattern matches, and `docs/rules.md` gives the syntax.
