### Added

- Each volume says how reads move its access times: `scan.volumes[].atime_updates` in every envelope that lists volumes, and `scan_volumes.atime_updates` in the index, one of `every_read` (`strictatime`, and on Linux a mount with no access-time option), `daily` (Linux `relatime`), `first_read` (macOS without `strictatime`: only the first read after a change moves them) or `never` (`noatime`, and any read-only volume); null where the scan did not read the options. `lazytime` decides nothing alone. On macOS `scan_volumes.options` names `strictatime` for a volume mounted so.

### Changed

- `stale --atime` keeps a file on a volume where only the first read after a change moves the access time (macOS's default) only when no read followed its last change, its access time earlier than its modification time: a file read since its change had been listed as untouched since that read. A file whose two times are equal (after `touch`, or unzipped from an archive that stores one time) is left out too, since no read moves such an access time. Each file is judged by its own volume, in a fresh scan and a saved one alike.
- `atime_unreliable` follows each volume's fact: none for a volume where every read moves the access times; for a `relatime` volume only when the age asked is under two days; for a macOS volume it names the narrower rule `stale` kept to; for `noatime` and read-only volumes, as before. `top` and `tree` under `--time atime` with a bound now give the same warning, with a hint to use `--time mtime`. A volume whose fact was not recorded warns by its mount options, as before.
- On macOS, `9p` and `virtiofs` mounts are network mounts and `tmpfs` a memory mount, as on Linux, and `acfs` (Xsan) a network mount, as Linux classes cluster filesystems.
- On macOS a mount point carries the `mount_root` flag (bit 6), as on Linux.
- Index format 3.0 (unreleased) gains these; a 3.0 file saved by a build of `main` before them opens and reads the new column as null (docs/index-format.md).

### Fixed

- A volume whose sizes the scan did not read is saved with NULL `total_bytes`, `free_bytes` and `used_bytes`, unknown, where the first two were saved as 0; the envelope still shows 0.
- A saved scan starts a volume at a mount root on its parent's device (a bind mount), as the scan does, so that `summary` of a saved scan counts such a mount out of the subvolume that holds it.
- A file's allocated size is bounded below 2⁶³ as the scan takes it in, so that a saved scan ranks a file a filesystem reports larger (only FUSE or a damaged filesystem does) first, as the scan does, where it ranked it last.
- `summary`'s per-volume sums saturate at the largest size, as a directory's totals do.
