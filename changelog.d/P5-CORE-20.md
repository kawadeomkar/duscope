### Fixed

- An incremental rescan on macOS no longer keeps a directory's saved contents after the directory was renamed away and back with something below it changed meanwhile: it reads whole each directory whose status-change time moved below one the history reports, and the whole tree where the root or a directory above it may have been renamed so, which a scan now checks by the status-change times it records of the root's path.
- `rescan`'s `--max-age` now bounds the time since the tree was last read whole: a chain of incremental rescans, each younger than the limit, is read whole again once the last full read is that old (`index_too_old`).
- A file an incremental rescan's options name (`--exclude-from`, `--ignore-from`, the configuration's cache rules) replaced by another with an older modification time now gives `options_changed`: a scan records each one's device, inode and status-change time, and a rescan whose file changes while it reads gives up as well.
- The history of an HFS+ volume, whose whole-second times cannot tell a directory from another put in its place within a second, is no longer used: its rescans read the whole tree (`fsevents_disabled`).
- An incremental rescan's recorded duration now counts its checks and replays, so the next rescan's replays get twice that, where it alternated between a replay and a full walk on a tree whose replay was the cheaper.

### Changed

- `docs/limits.md`, `docs/troubleshooting.md` and the man page's CAVEATS name what an incremental rescan cannot see: a file another user's process holds open for writing since before the scan, a file written through a mapping kept after its descriptor is closed, and a hole punched in a file with nothing else written.
