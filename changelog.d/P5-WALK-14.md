### Changed

- Saved scans record what each volume's filesystem counts as used (`df`'s used column on Linux; on macOS an APFS volume's container's) in a new column of `scan_volumes`, `used_bytes`, part of `index_version` 2.2 (docs/index-format.md). A release that saves 2.1 scans, such as v0.4.0, opens a 2.2 scan and ignores the column.

### Fixed

- On Linux, `summary`'s `unaccounted_bytes` and the viewer's "not found" no longer count the blocks a filesystem holds back for root, 5 % of an ext4 volume by default, as bytes used and not found: they are the bytes the filesystem counts as used, as `df` does, less those the scan found. A 1 GiB ext4 volume scanned whole had 67 MiB not found, where 4 KiB is. `free_bytes` stays the space any user can write. A scan saved by an earlier version keeps its figure.
- On macOS, a scan reads the size and free space of an APFS container once, when it meets the first of its volumes, and gives every volume of the container that reading. A scan of `/` read the Data volume's free space later than the root's, so a write in between made `unaccounted_bytes` count everything found on the Data volume as not found, and the figure changed from run to run.
