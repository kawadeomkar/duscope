### Changed

- A directory the excludes keep a scan out of (`--exclude`, `--exclude-from`, `--ignore-from`, `--exclude-caches`, `--skip-containers`, the configuration's `[excludes]`) no longer counts its own size in the totals, as `du --exclude` leaves an excluded directory out whole. Its row in a saved scan keeps its own size, and its totals are 0. A scan saved before keeps the totals it was saved with.
