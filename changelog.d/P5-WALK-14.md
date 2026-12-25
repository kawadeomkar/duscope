### Changed

- Saved scans are `index_version` 3.0 (docs/index-format.md): what their `unaccounted_bytes` stores changed on Linux (below), and `scan_volumes` has a new column, `used_bytes`, what each volume's filesystem counts as used (`df`'s used column on Linux; on macOS an APFS volume's container's). A release that saves 2.x scans, v0.4.0 and the releases before it, refuses a 3.0 scan, and this release refuses the scans they saved, each with the hint to scan again (`index_version_mismatch`, exit 5).

### Fixed

- On Linux, `summary`'s `unaccounted_bytes` and the viewer's "not found" no longer count the blocks a filesystem holds back for root, 5 % of an ext4 volume by default, as bytes used and not found: they are the bytes the filesystem counts as used, as `df` does, less those the scan found. A 1 GiB ext4 volume scanned whole had 67 MiB not found, where 4 KiB is. `free_bytes` stays the space any user can write.
- On macOS, a scan reads the size and free space of an APFS container once, when it meets the first of its volumes, and gives every volume of the container that reading. A scan of `/` read the Data volume's free space later than the root's, so a write in between made `unaccounted_bytes` count everything found on the Data volume as not found, and the figure changed from run to run.
