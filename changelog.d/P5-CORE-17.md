### Changed

- A directory the excludes keep a scan out of (`--exclude`, `--exclude-from`, `--ignore-from`, `--exclude-caches`, `--skip-containers`, the configuration's `[excludes]`) no longer counts its own size in the totals, as `du --exclude` leaves an excluded directory out whole. Its row in a saved scan keeps its own size, and its totals are 0. A scan saved before keeps the totals it was saved with.

### Fixed

- `-x`'s help, the `device_confined` field's description and the `duscope_scan` tool's `one_file_system` argument say what `-x` does: it keeps a scan on the root's mount. CAVEATS in `duscope man` and `docs/limits.md` list where that differs from GNU `du -x` on Linux: a mount point not entered counts its own size, a bind mount of the root's own filesystem is not entered, and a btrfs subvolume inside the root's mount is.
