### Changed

- A saved scan duscope may not open, or a `scans` directory it may not list, fails with `permission_denied` (exit 4), naming the file or directory, with a hint to `chmod` it or to run duscope as a user who can read it; another refusal by the system (the descriptor limit, a failing disk, a server gone) fails with `io_error`, which may be retried. Both were `index_corrupt` (exit 5, with a hint to scan again), and a `scans` that could not be listed read as holding no saved scans: `scans` answered "0 saved scans", `--scan ID` answered `scan_not_found`, and a verb on a path scanned again.
- When the newest saved scan of a path is damaged or cannot be opened, a verb still answers from the newest one it can read, and now says on stderr which file it passed over.
- An `index_version` that is not text, or not `major.minor` of digits alone (`3` stored as a number, `+3.0`), is refused with `index_version_mismatch`, as `docs/index-format.md` says, where a number was `index_corrupt` and `+3.0` read as 3.0.

### Fixed

- A save never replaces a saved scan. Where two scans drew the same id, the second save replaced the first scan's file; it now saves the second under a fresh id and says so on stderr. Where the filesystem cannot rename without replacing (NFS, some FUSE and overlay setups, some macOS volumes), the file is linked into place instead, and a filesystem that can do neither refuses the save.
- On macOS a save into a directory whose filesystem does not implement a full sync (`F_FULLFSYNC`) would fail after building the whole file; it now falls back to `fsync` there, as SQLite does.
- A save under a umask that clears the owner's read, write or search bit (`umask 0277`, `0477`, `0777`) left the directory of saved scans unusable, so it and every later save failed "Permission denied"; the directories a save makes are now 0700 and its file 0600 whatever the umask. On Linux that needs a C library that can set a mode without following a link (glibc 2.32 or later, or musl, with `/proc` mounted); without one, a umask that clears the owner's read bit still fails the save.
- A save into a `scans` directory that cannot be opened said "cannot remove …/scans"; it now says "cannot open". A save stopped by a disk quota, which SQLite reports as "disk I/O error", now says that a quota may be the cause.
- A read of an id past the scan's entry count failed "Query returned no rows"; it now names the id and the count.
- A saved scan read from a file `--trust` names outside an index directory had its grandparent taken for an index directory: a warning that it was not private, with a `chmod` for it, and its saved scans listed for a short id. Such a file is now shown by its full id, and nothing beside it is read.
- `docs/mcp.md` said every tool with no `scan_id` chooses its scan as `latest` does on the command line; it now says that `duscope_query`, `duscope_schema` and `duscope_explain` take the newest scan whatever its options.
