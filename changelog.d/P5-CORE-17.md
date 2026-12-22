### Changed

- A directory the excludes keep a scan out of (`--exclude`, `--exclude-from`, `--ignore-from`, `--exclude-caches`, `--skip-containers`, the configuration's `[excludes]`) no longer counts its own size in the totals, as `du --exclude` leaves an excluded directory out whole. Its row in a saved scan keeps its own size, and its totals are 0. `explain`'s `freeable_now_bytes` and `clean`'s plan still count it in the directory that holds it, since deleting that frees it. A scan saved before keeps the totals it was saved with.
- Under `--follow-symlinks` a directory reached through links is read once, however many links lead to it, as GNU `du -L` counts it once: a second link to it stays a link, and below a followed link a directory already reached through another link is left out. A chain of 15 directories, each but the last holding two links to the next, reached through one link, which a scan read as 32,767 directories, is read as 15.

### Fixed

- `-x`'s help, the `device_confined` field's description and the `duscope_scan` tool's `one_file_system` argument say what `-x` does: it keeps a scan on the root's mount. CAVEATS in `duscope man` and `docs/limits.md` list where that differs from GNU `du -x` on Linux: a mount point not entered counts its own size, a bind mount of the root's own filesystem is not entered, and a btrfs subvolume inside the root's mount is.
- `summary`'s `du_compatible_bytes`, CAVEATS and `docs/limits.md` say how a path's figures count a hard-linked file: at the link the scan charges, as on the path's line in one `du` run over the scan's root, so a directory holding only later links of a file counts nothing for it, where `du -s` of the directory alone counts it.
