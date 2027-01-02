# Index format

Each saved scan is one SQLite file, `scans/<scan_id>.db` under the index
directory, mode 0600. The index directory is the one `--index-dir`,
`DUSCOPE_INDEX_DIR` or the configuration file's `index_dir` names, else
`$XDG_CACHE_HOME/duscope` (an absolute `XDG_CACHE_HOME`), else
`~/Library/Caches/duscope` on macOS and `~/.cache/duscope` on Linux. duscope writes the file once,
after the scan, and never changes it: a rescan writes a new file, and a save
never replaces a file at its name ([limits](limits.md#a-save-never-replaces-a-saved-scan)).
This page
describes `index_version` 3.0, whose DDL is
[schemas/index/v3.sql](../schemas/index/v3.sql).

## Reading the file

Open it read-only. The file never changes, so `immutable=1` spares SQLite its
locks:

```sh
sqlite3 'file:/path/to/a3f9c2e81b07.db?mode=ro&immutable=1'
```

```sql
-- The ten largest directories under the root.
SELECT CAST(name AS TEXT), cum_allocated
FROM dirs WHERE parent_id = 0
ORDER BY cum_allocated DESC LIMIT 10;

-- The largest files anywhere under directory 1234: a subtree is an id range.
SELECT CAST(f.name AS TEXT), f.allocated
FROM dirs AS d JOIN files AS f ON f.id BETWEEN d.id AND d.last_id
WHERE d.id = 1234
ORDER BY f.allocated DESC LIMIT 10;

-- Bytes on disk, each hard link and clone counted once.
SELECT SUM(allocated * charged) FROM files;
```

DuckDB reads the file through its `sqlite` extension:

```sql
INSTALL sqlite;
LOAD sqlite;
ATTACH '/path/to/a3f9c2e81b07.db' AS scan (TYPE sqlite, READ_ONLY);
SELECT ext, n, allocated FROM scan.type_stats ORDER BY allocated DESC LIMIT 10;
```

Names are BLOBs: `CAST(name AS TEXT)` in SQLite, `decode(name)` in DuckDB
(which fails on bytes that are not UTF-8). `scan_meta.value` declares no type
and holds both integers and text; if DuckDB reports a type mismatch reading it,
`SET sqlite_all_varchar = true` reads every column as text.

`duscope schema` prints these tables with their columns (type, nullability,
the platforms that fill them) and their rows in the newest saved scan of the
current directory. `duscope query --sql` runs one read-only `SELECT` over them
in a sandbox and prints the rows in the envelope (`{columns, rows, row_count,
truncated}`; a BLOB as `{"$bytes": "<base64>"}`):

```sh
duscope query ~ --sql "SELECT path(id), human_size(allocated) FROM files
                       WHERE under(id, :root_id) ORDER BY allocated DESC LIMIT 10"
```

- **What a statement may do.** Read the tables above (not `sqlite_schema`,
  views or other databases) through SQLite's core, date and JSON functions
  (an aggregate may run over a window, as `sum(allocated) OVER (…)`); every
  write, `PRAGMA`, `ATTACH`, transaction, window-only function (`row_number`,
  `rank`, …) and other function is refused (`sql_denied`). A statement without a `LIMIT` of its own
  returns 25 rows at most; `--max-rows` (10,000 at most) caps one with a
  `LIMIT`. `--timeout` (5 s, at most 60) stops it (`sql_timeout`), and SQLite
  may use 256 MiB of memory for it. The statement may be 100,000 bytes long;
  past that, or past another of the limits listed under SQL QUERIES in
  `duscope man` (columns and terms, nesting, a value's length and that of a
  row SQLite sorts or stores, a pattern's length, the program SQLite compiles
  it to), it is refused (`sql_denied`), and the message names the limit.
- **duscope's functions.** `path(id)` is an entry's absolute path (a BLOB where
  it is not UTF-8), `human_size(bytes)` a size as tables show it
  (`412.3 GiB`), and `under(id, root_id)` 1 when `id` is `root_id` or below it.
- **Parameters.** `:root_id` is the entry of the path `query` was given (the
  scan's root by default) and `:root_last` the last id below it, so a subtree
  is `id BETWEEN :root_id AND :root_last`. No other parameter is bound: a
  statement that names another (`$root_id`, `?1`, `?`) is a usage error
  (exit 2) that names it, and so is a `?1` or `?2` after `:root_id` or
  `:root_last`, which SQLite would read as them. One whose parameters SQLite
  numbers past ten (eleven names, or `?10` and one more) is told "too many
  SQL variables", a usage error too.

## Conventions

- **Ids.** Every entry has an id, numbered in pre-order from 0 (the root) in one
  sequence across `dirs` and `files`. A directory's own files come before its
  subdirectories, so its subtree is `id .. last_id` and its own files are
  `id + 1 .. files_end`. Siblings are ordered by name, bytewise
  (`sibling_order`).
- **Sizes** are bytes. `apparent` is the length of the data (`st_size`);
  `allocated` the space the filesystem allocated for it (`st_blocks × 512` on
  Linux, every fork's allocation on macOS, which is what `du` adds up).
  Sizes, totals and counts are unsigned 64-bit values. A sum of sizes (a
  directory's `cum_*`, a `type_stats` row) that would pass 2⁶⁴ − 1, which only
  sparse files that large make, stays at 2⁶⁴ − 1, and the bytes the
  [accounting](#accounting) takes off for later links and clones come off
  that; no warning says so. One file's `apparent`, a signed `st_size`, stays
  below 2⁶³, and so does its `allocated`: a size past 2⁶³ − 512, which only
  FUSE or a damaged filesystem reports, is stored as 2⁶³ − 512, the largest
  whole number of 512-byte blocks below 2⁶³, and the scan's answers use that
  figure too.
- **Times** are signed nanoseconds since the Unix epoch, UTC.
- **Names and paths** are the bytes the filesystem returned, stored as BLOBs:
  Linux names need not be UTF-8.
- **Unsigned 64-bit values** (`dev`, `ino`, `clone_id`, and the sizes, totals
  and counts above) are stored as the signed 64-bit integer with the same bits,
  so a value above 2⁶³ − 1 reads as negative: SQL sorts it before 0, and its
  `SUM` stops with `integer overflow`.
- **Booleans** are integers, 0 or 1.
- **Platform columns.** A column marked macOS or Linux is NULL, or a flag bit
  stays 0, on the other platform.

## Tables

### `scan_meta`

One row per key; every key in [`scan_meta` keys](#scan_meta-keys) is present.
WITHOUT ROWID.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `key` | TEXT | no | the key |
| `value` | none | yes | the key's value: an integer or text, by key |

### `scan_volumes`

One row for every volume the scan met, whether it entered it or not: a scan of
`/` on macOS meets the sealed System volume, the Data volume and any external
disks.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `dev` | INTEGER | no | device id, as in `dirs.dev` |
| `mnt_id` | INTEGER | no | mount id: the kernel's unique mount id on Linux 6.8 and later, its reusable one before; the device id on macOS |
| `mount_point` | BLOB | no | where the volume is mounted |
| `fs_type` | TEXT | no | filesystem type as the kernel names it, lower-cased (`apfs`, `ext4`, `nfs4`, …) |
| `read_only` | INTEGER | no | 1 when mounted read-only |
| `entered` | INTEGER | no | 1 when the scan walked into the volume |
| `reason` | TEXT | yes | why the scan did not enter it: `kernel`, `network`, `one_file_system`, `bind_cycle`, or `excluded_cache` for a mount point holding a `CACHEDIR.TAG` under `--exclude-caches`; NULL when it did |
| `case_sensitive` | INTEGER | yes | 1 when names that differ only by case are different names; NULL where it cannot be told without entering the volume |
| `normalization` | TEXT | no | `insensitive` when the NFC and NFD forms of a name are the same name (APFS, HFS+), else `none` |
| `fsevents_uuid` | TEXT | yes | macOS: the UUID of the volume's FSEvents database, upper-case and hyphenated, for incremental rescans; NULL on Linux, for a volume the scan did not enter, and where macOS keeps no history of the volume (logging turned off with `.fseventsd/no_log`, a disk image attached with `-nobrowse`) |
| `fsevents_event_id` | INTEGER | yes | macOS: the system's latest FSEvents event id, read before the scan read anything, so every later change has a larger id; NULL where `fsevents_uuid` is |
| `os_build` | TEXT | yes | macOS: the build of the system the event id was read under (`kern.osversion`), since an upgrade can discard the history; NULL where `fsevents_uuid` is |
| `total_bytes` | INTEGER | yes | the volume's size when the scan met it; on macOS, the size of its APFS container, which each volume of the container reports, as the scan read it when it first met one of them; NULL where the scan read no sizes for it (a network or kernel mount it did not enter, or one the system reports no blocks for), as `free_bytes` and `used_bytes` are then |
| `free_bytes` | INTEGER | yes | the bytes free on it for an unprivileged user, read as `total_bytes` is; NULL where `total_bytes` is |
| `options` | TEXT | yes | its mount options, comma-separated (`rw,noatime`), in `mount(8)`'s words; on macOS, `strictatime` for a volume mounted so, which no other macOS tool shows by that name |
| `used_bytes` | INTEGER | yes | the bytes its filesystem counts as used, read as `total_bytes` is: its blocks less all its free blocks (`f_blocks − f_bfree`, `df`'s used column), so that the blocks held back for root (ext4's 5 % by default) count free, where `free_bytes` leaves them out; on macOS, for an APFS volume, its container's, the container's size less its free space; NULL where `total_bytes` is |
| `atime_updates` | TEXT | yes | how reads move the access times of its files (`files.atime`, `dirs.atime`), from its mount options: `every_read` (`strictatime`, and on Linux a mount with no access-time option), `daily` (Linux `relatime`: a read moves it when it is older than the last change or a day old), `first_read` (macOS without `strictatime`: only the first read after a change moves it) or `never` (`noatime`, and a read-only volume); `lazytime` decides nothing alone, since it delays only the writing of the time to the disk. NULL where the scan did not read the options, and in a scan saved before it was recorded ([3.0](#30)) |

### `dirs`

One row per directory, the root included.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `id` | INTEGER | no | the directory's id; the root is 0 |
| `last_id` | INTEGER | no | the last id of its subtree; equal to `files_end` when it has no subdirectory |
| `files_end` | INTEGER | no | the id of its last own file; equal to `id` when it has none |
| `parent_id` | INTEGER | yes | the id of the directory it is in; NULL for the root |
| `depth` | INTEGER | no | levels below the root; the root is 0. At most 65,535: a directory deeper than that, past any path the systems can name, stores 65,535, so the depth filters cannot tell the deepest directories apart |
| `name` | BLOB | no | its name; for the root, the root's path (`scan_meta.root`) |
| `apparent` | INTEGER | no | the directory's own apparent size, not its contents' |
| `allocated` | INTEGER | no | the directory's own allocated size, not its contents' |
| `cum_apparent` | INTEGER | no | apparent bytes of the subtree, itself included, a hard-linked file counted once and each directory at its own `apparent` (as GNU `du --apparent-size` before coreutils 9.2 counts; 9.2 and later, Ubuntu 24.04's 9.4 among them, count a directory as 0); 0 for a directory the excludes kept the scan out of ([Accounting](#accounting)) |
| `cum_allocated` | INTEGER | no | allocated bytes of the subtree, itself included, each hard link and clone group counted once, at its charged member; 0 for a directory the excludes kept the scan out of |
| `cum_du_compatible` | INTEGER | no | allocated bytes of the subtree, hard links counted once and clones not deduplicated: what `du` prints for it on APFS and ext4 in a run over the scan's root ([Accounting](#accounting)); 0 for a directory the excludes kept the scan out of |
| `n_files` | INTEGER | no | entries in the subtree that are not directories |
| `n_dirs` | INTEGER | no | directories in the subtree, itself excluded |
| `mtime` | INTEGER | no | modification time; 0 where the tree's source gave none (`scan_meta.times_absent`) |
| `ctime` | INTEGER | yes | inode change time, which moves on rename, link, chmod and chown; NULL in an import, whose file gives none |
| `max_mtime` | INTEGER | no | the newest `mtime` in the subtree, itself included |
| `dev` | INTEGER | no | device id |
| `flags` | INTEGER | no | [flag bits](#flags) |
| `errors` | INTEGER | yes | the errno that kept the directory from being read whole, numbered as the system that wrote the file numbers it: the directory is listed with no children, or with those read before the error; NULL when no error did, so also for a directory the scan did not enter, and for one that went before or while it was read (`vanished`) |
| `atime` | INTEGER | yes | the directory's own access time; NULL unless the scan collected `full` attributes; how far it shows the last read, its volume's `scan_volumes.atime_updates` says |
| `btime` | INTEGER | yes | its creation time; NULL unless collected and the filesystem has one |
| `mode` | INTEGER | yes | its mode bits; NULL unless collected, or in an import, given by its file (ncdu's `-e`) |
| `uid` | INTEGER | yes | its owner's user id; NULL unless collected or given, as `mode` |
| `gid` | INTEGER | yes | its group id; NULL unless collected or given, as `mode` |
| `vanished` | INTEGER | yes | entries the directory listed that were gone before the scan could read them (`ENOENT`, `ESTALE`), the directory itself counted once when it went; 0 when none were; NULL in an import, and in a 3.0 file saved by a build of `main` before it |

### `files`

One row per entry that is not a directory: regular files, symbolic links,
sockets, FIFOs and devices.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `id` | INTEGER | no | the entry's id |
| `parent_id` | INTEGER | no | the id of its directory |
| `name` | BLOB | no | its name |
| `apparent` | INTEGER | no | apparent size; a symbolic link's is the length of its target |
| `allocated` | INTEGER | no | allocated size, the inode's own even for a hard link counted elsewhere; 0 for devices and sockets |
| `charged` | INTEGER | no | 1 when this row's `allocated` counts in `cum_allocated`; 0 for every hard link and clone but the charged one |
| `mtime` | INTEGER | no | modification time; 0 where the tree's source gave none (`scan_meta.times_absent`) |
| `ctime` | INTEGER | yes | inode change time; NULL in an import, whose file gives none |
| `atime` | INTEGER | yes | access time; NULL unless the scan ran with `--attrs full`; how far it shows the last read, its volume's `scan_volumes.atime_updates` says |
| `btime` | INTEGER | yes | creation time; NULL unless `--attrs full`, and on a filesystem that keeps none (Linux reports it for ext4, XFS, btrfs, ZFS, F2FS, bcachefs, ntfs3, exFAT and FAT) |
| `mode` | INTEGER | yes | `st_mode`, file type and permission bits; NULL unless `--attrs full`, or in an import, given by its file (ncdu's `-e`) |
| `uid` | INTEGER | yes | owner's user id; NULL unless `--attrs full` or given, as `mode` |
| `gid` | INTEGER | yes | owner's group id; NULL unless `--attrs full` or given, as `mode` |
| `nlink` | INTEGER | yes | hard links to the inode; NULL in an import whose file marks a hard link without its count (ncdu 1's `hlnkc` alone) |
| `kind` | TEXT | no | `file`, `symlink` or `other` (a socket, a pipe, a device, or a kind the system does not name) |
| `flags` | INTEGER | no | [flag bits](#flags) |
| `ext` | TEXT | no | the extension by-type classifies by: the last suffix of the name, lower-cased, at most 16 bytes of letters, digits, `+`, `~` and `-`, with `tar.gz`, `tar.bz2`, `tar.xz`, `tar.zst` and `tar.lz4` kept whole; empty for a dotfile, an undotted name and a trailing dot |

### `hardlinks`

One row per inode with more than one link (not a directory) that the scan met.
WITHOUT ROWID.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `dev` | INTEGER | no | device id |
| `ino` | INTEGER | no | inode number |
| `first_id` | INTEGER | no | the lowest id among its links: the one charged with its bytes, unless the inode is also a clone member (its row in `shared_members` has a `clone_first`), which is charged at its clone group's `first_id` instead |
| `nlink` | INTEGER | no | links to the inode; in an import whose file gives no count, the links it lists and at least 2, the fewest a hard link has |
| `seen` | INTEGER | no | links the scan met; fewer than `nlink` when some lie outside the scan |

### `clones`

One row per clone group: files that share their blocks through APFS clones.
macOS scans with `--clones` (the default) only. WITHOUT ROWID.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `dev` | INTEGER | no | device id |
| `clone_id` | INTEGER | no | the clone id APFS reports for the group |
| `first_id` | INTEGER | no | the lowest id in the group: the member charged with its bytes, for every member, hard-linked ones included |

### `shared_members`

One row per file that is one of several links of an inode, or a member of a
clone group, naming its groups: how `explain` tells the links and members
inside a subtree from those outside it.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `id` | INTEGER | no | the file's id |
| `link_first` | INTEGER | yes | `hardlinks.first_id` of its inode; NULL when it has one link |
| `clone_first` | INTEGER | yes | `clones.first_id` of its clone group; NULL when it is not a clone, and for every link of a cloned inode but its lowest, whose bytes count once, at the group |

### `scan_errors`

One row per entry a directory listed but the scan could not read; a directory
that could not be read whole has its errno in `dirs.errors` instead. WITHOUT
ROWID.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `dir_id` | INTEGER | no | the id of the directory that listed it |
| `name` | BLOB | no | the entry's name |
| `errno` | INTEGER | no | the error, its errno as the system that wrote the file numbers it |

### `type_stats`

The whole scan's files by extension, counted as the totals are: a hard-linked
file once, at its charged link; a clone's allocated bytes at its charged
member and its apparent bytes at every member.

| Column | Type | NULL | Meaning |
| --- | --- | --- | --- |
| `ext` | TEXT | no | the extension, as in `files.ext`; empty for files without one |
| `n` | INTEGER | no | files |
| `allocated` | INTEGER | no | their allocated bytes |
| `apparent` | INTEGER | no | their apparent bytes |

## Indexes

Created after the rows are inserted:

| Index | Columns | For |
| --- | --- | --- |
| `dirs_parent_name` | `dirs (parent_id, name)` | resolving a path downwards, one component at a time, and listing a directory's subdirectories |
| `files_allocated` | `files (allocated DESC)` | the largest files |
| `dirs_errors` | `dirs (id) WHERE errors IS NOT NULL` | the unreadable directories of a subtree, counted without reading every row |
| `dirs_excluded` | `dirs (id) WHERE flags & 3072 != 0` | the directories the excludes kept the scan out of (flags bits 10 and 11) |
| `files_dataless` | `files (id) WHERE flags & 4 != 0` | the dataless files (flags bit 2), which `summary`, `explain` and the `dataless_present` warning add up without reading every file |
| `dirs_automount` | `dirs (id) WHERE flags & 16384 != 0` | the automount points the scan did not enter (flags bit 14), which the `mounts_excluded` warning counts without reading every row |

There is no name or extension index, and no path column: a path is resolved
through `parent_id`, and a directory's own files are an id range. For the
largest files of a small subtree the id range is faster than `files_allocated`;
where the file has the index, duscope chooses between them itself (with
`INDEXED BY`), since SQLite's planner prefers the range even where the index is
thousands of times faster. On a file without a usable one duscope reads the
tables, and answers every query alike, only more slowly
([Compatibility](#compatibility)).

The indexes are built once, after the rows, with SQLite's default page cache
(about 2 MB). SQLite sorts each index's keys in that much memory and spills the
rest to a temporary file, with a second one to merge them past 16 sorted runs:
in `SQLITE_TMPDIR` if that is set, else `TMPDIR`, else the first writable of
`/var/tmp`, `/usr/tmp` and `/tmp`, and as a last resort the current directory.
Each file has mode 0600 and no directory lists it, so nothing of it remains:
on Linux SQLite opens it with `O_TMPFILE` where the filesystem allows, and
otherwise gives it a random name and unlinks it as it opens it. They hold the keys
being sorted: each directory's name with two ids, and each file's size on disk
with its id, about a dozen bytes beside the name, never a file's name or a
path. Where a temporary directory cannot hold them the file is built again with
the sort in memory; [SECURITY.md](../SECURITY.md) says what they hold and what
that reveals.

## Flags

`dirs.flags` and `files.flags` hold these bits. A bit a platform cannot set
stays 0; bits 7 to 11, 13 and 14 are set on directories only, and bit 12 on files only.

| Bit | Value | Name | Set on | Meaning |
| --- | --- | --- | --- | --- |
| 0 | 1 | sparse | macOS | the file has holes |
| 1 | 2 | compressed | macOS, Linux | the filesystem compresses the file |
| 2 | 4 | dataless | macOS | the content lives in the cloud and is not on disk |
| 3 | 8 | purgeable | macOS | the system may delete the file to free space |
| 4 | 16 | may_share | macOS | the file may share blocks with another, though no clone id says with which |
| 5 | 32 | shares_all | macOS | every block of the file is shared with a clone |
| 6 | 64 | mount_root | macOS, Linux | the entry is the root of a mount: a directory, or on Linux a file mounted on its own (a bind mount); a volume starts at a directory with it set, or whose `dev` differs from its parent's |
| 7 | 128 | subvolume | Linux | the directory is a btrfs subvolume or a ZFS dataset |
| 8 | 256 | firmlink | macOS | the directory is a firmlink into the Data volume |
| 9 | 512 | upper_bound | macOS | the directory's totals are an upper bound: a file under it may share blocks with another that no clone id names |
| 10 | 1024 | excluded | macOS, Linux | the scan listed the directory but did not enter it, because an exclude pattern matched it |
| 11 | 2048 | excluded_cache | macOS, Linux | the scan listed the directory but did not enter it, because a cache rule matched it (`--exclude-caches`) |
| 12 | 4096 | later_link | macOS, Linux | a later link of a hard-linked file: its bytes, apparent ones too, count at its first link |
| 13 | 8192 | skipped_containers | macOS, Linux | the scan listed the directory but did not enter it, because it is one of the home's containers (`--skip-containers`); always set beside bit 10, so a reader that knows no bit 13 reads it as excluded |
| 14 | 16384 | automount | Linux | the scan listed the directory but did not enter it, because it is an automount point the kernel had not mounted, which entering would have mounted; it has no row in `scan_volumes`, and a reader that knows no bit 14 reads it as an empty directory |

## Accounting

- **Hard links.** A file with several links is charged to the link with the
  lowest id, so two scans of an unchanged tree charge the same directory. Every
  link's row keeps the inode's own `allocated`; `charged` says which one counts
  in the totals. `SUM(allocated)` over a subtree is the per-path view,
  `SUM(allocated * charged)` the deduplicated one. An inode that is also a
  member of a clone group is charged at the clone group's `first_id`, as a
  clone, and none of its links is: `shared_members` tells which applies (its
  lowest link's row names both groups), and `charged` is right either way.
- **Clones.** A clone group is charged to its member with the lowest id; the
  others have `charged = 0`. A file flagged `may_share` without a clone id
  makes its directories' totals an upper bound.
- **`du` compatibility.** `cum_du_compatible` counts hard links once and
  clones at every member, which is what `du` reports on both APFS and ext4.
  `cum_apparent` counts hard links once and each directory at its own size,
  as Apple's `du -A` and GNU `du --apparent-size` before coreutils 9.2 do
  (Apple's rounds each entry up to 512 bytes; duscope and GNU's count bytes);
  GNU coreutils 9.2 and later, Ubuntu 24.04's 9.4 among them, count a
  directory's apparent size as 0. A hard-linked file counts at its charged
  link, so a directory's figure is its line in one `du` run over the scan's
  root (where `du` meets the links in the same order), not what `du -s` counts
  for the directory alone: a directory that holds only later links of a file
  counts nothing for it.
- **Excluded directories.** A directory the excludes kept the scan out of
  (flag bit 10, 11 or 13) keeps its own `apparent` and `allocated` on its row
  and counts in no total, as `du --exclude` leaves it out whole: its `cum_*`
  columns are 0, and its parent's leave it out. Deleting the directory
  that holds it frees those blocks all the same, so `explain`'s
  `freeable_now_bytes` and `clean`'s plan add them back (`allocated` less
  `cum_allocated` of each such row under it). That is the rule of
  `index_version` 2.2 and later; a 2.0 or 2.1 file that a release wrote,
  which duscope refuses since 3.0, counted the directory's own size in its
  totals ([2.2](#22)). A directory
  listed and not entered for any other reason (a mount under `-x`, a
  network or kernel filesystem, an automount point) counts its own size, as
  BSD `du -x` counts a mount point.

## `scan_meta` keys

| Key | Value | Meaning |
| --- | --- | --- |
| `index_version` | TEXT | this file's version, `major.minor`: `3.0` (`2.1` from v0.3.0, `2.0` before it) |
| `scan_id` | TEXT | the scan's id: the first 12 lowercase hex digits of SHA-256(root ‖ `started_at` ‖ 8 random bytes), and the file's name |
| `root` | BLOB | the scanned root, symbolic links resolved |
| `root_as_given` | BLOB | the root as it was typed |
| `started_at` | INTEGER | when the scan started |
| `finished_at` | INTEGER | when it finished |
| `attrs` | TEXT | `basic`, or `full` when the scan collected `atime`, `btime`, `mode`, `uid` and `gid`; an import is `basic`, and holds the `mode`, `uid` and `gid` its file gives (ncdu's `-e`) |
| `options` | TEXT | the scan's options as JSON: `clones`, `one_file_system`, `include_network`, `follow_symlinks`, `excludes`, `exclude_files` and `ignore_files` (absolute, as UTF-8, a byte that is not replaced by U+FFFD), `exclude_files_raw` and `ignore_files_raw` (present only when one of those paths is not UTF-8: in its place, its bytes in standard, padded base64, and null for one that is UTF-8), `exclude_caches`, `caches_extra` (the extra cache rules under `exclude_caches`, else null), `caches_extra_raw` (its bytes in base64, present only when they are not UTF-8), `skip_containers` (present, and true, only when the scan left the home's containers out), `threads`, `size_kind`; `rescan` scans with them again, reading each file by its bytes where they are given, and a key a file lacks reads as its default. Beside them, what the next incremental rescan checks the scan against, each written where it is known: `full_read_started_at` (written by an incremental rescan that read only what changed: when its tree was last read whole, Unix nanoseconds, carried on from its saved scan), `option_files` (each file the options name, by its path as the options spell it, with its `dev`, `ino` and `ctime` before the scan read it; the list verbs and `scan --reuse` check them too, and take no scan whose file changed for one of their options), `option_file_sha256` (the SHA-256 of each of those files' bytes, 64 lowercase hex digits, by the same paths: of the bytes the scan built its patterns from, read once, after the stamp. A file written again within the tick of its `ctime`, or on FAT and exFAT given its times back, keeps the stamp, not its bytes; the list verbs, `scan --reuse` and an incremental rescan take the scan only while each file holds them. A file named as a descriptor of the process, `/dev/stdin`, `/dev/fd/N` or `/proc/self/fd/N` or a link to one, has its stamp in `option_files` and no key here: another run's descriptor holds other bytes, so no list verb, `scan --reuse` or incremental rescan takes a scan whose options name one), and `path_ctimes` (macOS: the ctimes of the root and of each directory above it up to its volume's root, root first); a file without the first read the whole tree, and is measured from its own start, one without the last is not checked by it, and one with no stamp for a file its options name is not rescanned from the history |
| `platform` | TEXT | the operating system and its kernel or Darwin version |
| `scanning_uid` | INTEGER | the user id the scan ran as |
| `thread_count` | INTEGER | the worker threads the walk ran |
| `size_kind` | TEXT | the size output shows by default, `allocated` or `apparent`; both are stored |
| `volume_total` | INTEGER | the size of the root's volume |
| `volume_free` | INTEGER | the bytes free on it for an unprivileged user |
| `unaccounted_bytes` | INTEGER | for a root that is a mount point, the volume's used bytes (its `used_bytes`) the scan did not find on it and on the volumes it shares them with (on macOS, the other volumes of its APFS container); NULL for any other root |
| `error_count` | INTEGER | directories and entries the scan could not read |
| `vanished_count` | INTEGER | entries that disappeared during the scan |
| `excluded_count` | INTEGER | files left out and directories not entered because an exclude or cache rule matched them, or `--skip-containers` left them out |
| `clones_unavailable` | INTEGER | 1 when clones were to be counted on a filesystem that reports no clone ids (every one but APFS) |
| `n_entries` | INTEGER | rows in `dirs` and `files` together |
| `incremental` | INTEGER | 1 when an incremental rescan wrote the file |
| `parent_scan_id` | TEXT | the scan a rescan started from; NULL for a fresh scan |
| `source` | TEXT | `scan`, or `import:ncdu`, `import:gdu` or `import:gpscan` for a tree `import` read from another tool's file; `latest` never names an import: a verb reads one where `--scan` names it |
| `tool_version` | TEXT | the duscope version that wrote the file, `major.minor.patch` |
| `sibling_order` | TEXT | how siblings are ordered: `bytewise` |
| `times_absent` | INTEGER | 1 when the tree's source left out the modification time of an entry, as an ncdu export made without `-e` does for every entry, and a `.gpscan` whose elements lack `modified`: such an entry's `mtime` is 0, and every age question refuses the scan (`stale`, `--older-than`, `--newer-than`, `--since`, `--until`, `--sort mtime`: `attrs_not_collected`); 0 otherwise, as for every scan |
| `size_measure` | TEXT | the one size the tree's source held, which `apparent` and `allocated` both hold: `apparent` for a `.gpscan` of GrandPerspective's logical measure, `allocated` for one of its physical measure (`size_kind` names the same); NULL where the source held both, as a scan and an ncdu or gdu import do |

An import holds what its file held. No format it reads holds a change
time, an access time or a creation time, so an import stores none
(`ctime`, `atime` and `btime` NULL), and `--time ctime` refuses it
(`attrs_not_collected`); `stale` judges its modification times alone and
says so in a warning. The owners and modes are kept where the file gives
them (ncdu's `-e`), and `export --format qdirstat`, which needs them,
refuses an import without them. A link count the file does not give is
NULL, a modification time it does not give is 0 and `times_absent` says
so, and a `.gpscan`'s one size stands for both, as `size_measure` says (a
`.gpscan` measured by tally, a count of files, is refused).

Beside the keys the `options` row lists, a scan's options hold
`exclude_dialect`, `glob`, where an exclude pattern ending in `/` may lie
among them: one of `excludes` ends in `/`, or `exclude_files` names a file,
whose lines the options do not hold. The scan read each such pattern as a
glob whose `/` leaves out directories only. Earlier builds read it as a
gitignore line and wrote no such key, so a scan whose options may hold such
a pattern but lack the key read its patterns otherwise: `scan --reuse` and
the list verbs do not take it for a scan of the same options, and a
`rescan` of it reads the whole tree. The options of every other scan hold
no `exclude_dialect`.

## Compatibility

A reader opens every minor version of its major and ignores the columns,
tables, `scan_meta` keys and flag bits it does not know: it reads `flags`
through masks of the bits it knows. A minor version only adds plain nullable
columns (without a default, not generated, in no key), tables, keys or flag
bits, and each addition takes one; adding or dropping a
secondary index changes no version. A change to what an existing column means
is a new major version (2.2, which only builds of `main` wrote, changed
what an excluded directory's totals count as a minor; [2.2](#22)). A reader
refuses a file of any other major, older or newer, and an `index_version`
that is not `major.minor` (text, each part ASCII digits alone: not `+3.0`,
nor `3` or `3.0` stored as a number), before it reads the other tables:
`index_version_mismatch`, exit 5, with a hint to scan again. `scans` counts
the files of an older major it finds, and `scans --prune` removes them.

A reader relies on no secondary index. duscope names `files_allocated`
(`INDEXED BY`, for `top --files`, `stale` and `by-type`'s examples) only when
the file has a usable one: an index of that name on `files`, neither partial nor
unique, whose first key is `allocated`, in either direction. It names
`dirs_parent_name` (`INDEXED BY`, for a directory's subdirectories and a name
in a directory) only when SQLite plans a search of `dirs` through it on
`parent_id`. Otherwise it reads the tables: a directory's subdirectories from
sibling to sibling (the first after its own files, each next after the last id
of the one before), never by reading the rest of `dirs` again for each
directory. A file without either answers every query alike, only more slowly.
A file never carries SQLite's statistics (`sqlite_stat1` and the others, which
only `ANALYZE` writes): they would move the planner off an index, and a file
with them is refused.

## What duscope opens

An index file may come from anyone, so duscope reads one only from its index
directory, or where `--trust FILE` names it; `--scan` naming a file anywhere
else is refused before the file is opened (`untrusted_index`, exit 1).

duscope opens every index file the same way, trusted or not ([SECURITY.md](../SECURITY.md)):

- **Once, and only a regular file.** A FIFO, a device or a symbolic link at
  the path is refused unopened; the file is opened without waiting and
  checked again once open, and its budget below is drawn from that open
  file. duscope waits 10 s at most for SQLite's open of it. On macOS SQLite
  reads that same open file (`/dev/fd/N`) whatever the path names by then,
  or the file is refused; on Linux it opens the path, its directory made
  canonical, and refuses a symbolic link at any component of it. A link
  refused is one there when duscope or SQLite looks: someone who can write in
  the index directory, or in a directory above it, can swap `scans` or that
  directory for a link after the look, and the scan the link leads to is
  then read, under the same checks. Keep the index directory private (0700,
  as duscope makes it).
- **Checked on every connection.** Each connection to the file, `query
  --sql`'s sandbox included, has its schema, its tables' layout and its page
  size checked before its first statement, and reads that schema for as
  long as it is open.
- **Read-only and immutable.** Defensive mode is on and the schema is
  untrusted. A `-wal` or `-journal` file beside a saved scan is never read,
  as `immutable=1` reads none: duscope answers from the saved file alone,
  where SQLite's own shell, given a plain path, would read an edit someone
  left in a WAL there. SQLite's heap is held to 256 MiB in the process: a read that
  needs more, as one that meets an index key overflowing into hundreds of
  megabytes would, fails `index_corrupt`.
- **Switched off.** Views, triggers and attached databases. A view is never
  read, even one named as a table, and no trigger fires.
- **Limits.** No statement, the schema's own included, may be longer than
  4 KiB, and no string or BLOB longer than 4 KiB, the root's path, but a
  value of `scan_meta` or `scan_volumes`, which may be 1 MB. A name below
  the root (`dirs`, `files`, `scan_errors`) may be at most 1 KiB, and a
  verb that reads a longer one fails `index_corrupt` (`explain` aside). The
  pages may be no smaller than 4,096 bytes, the size duscope writes.
  `scan_meta` may have at most 64 rows, and 2 MiB of keys and values. The
  names of the 256 entries of each block of ids (0 to 255, 256 to 511, and
  so on) may take at most 4 MiB. A read of every row of a table
  (`scan_volumes`, `scan_errors`, and `rescan`'s reads of the scan it starts
  from: `dirs`, `scan_volumes`, `scan_errors`, `shared_members`, the entries
  it takes as changed lately, and the directories and files it carries
  over) may give no more bytes of names and text values, with 8 for each
  row, than the file holds. An incremental `rescan` (macOS) holds the
  directories it reads again for an entry changed lately, or where the scan
  entered another volume, by their ids, not their paths, and replays the
  history of a volume at 64 places where the scan entered it at most, 256 in
  all. (`query --sql` runs its statement in a sandbox, a connection of its
  own, checked as every connection is, with limits of its own.)
  Every statement stops after 65,536 steps for each page the file holds, at
  least 1,048,576 and at most 2^35, failing `index_corrupt`: an honest file
  never comes near it, while one whose pages lead back to one another
  fails. The pages a file holds are its page count, but where its blocks
  on disk (`st_blocks`) hold fewer than an eighth of them, the data it
  holds are asked (`lseek`'s `SEEK_DATA` and `SEEK_HOLE`): a file whose data
  fill fewer than half the pages it claims is refused as it opens, and one
  whose data fill more is read with the larger of 8 for each page the
  blocks hold and the pages its data fill. A file whose blocks hold an
  eighth of its claim or more is read with its claim, up to 8 times the
  pages its blocks hold. So a file claiming a length it does not hold (a
  sparse file, whose holes hold no data) earns nothing by it, while an honest
  file, data from end to end, keeps its budget on a filesystem that compresses
  it or has not yet counted its blocks (OpenZFS, seconds after a save). Where
  the filesystem does not say where the data lie (an NFSv3 client; OpenZFS for
  a file whose writes have not synced), a file keeps its claim, and the
  ceiling and the heap limit alone hold a crafted one. A refusal at open, and
  one where the budget was cut, say what the file claims and what it holds.
- **The shape.** Each table of this document that a file has must have the
  columns listed for it, of the type and nullability listed (a column
  listed as nullable may be declared `NOT NULL`, as the 3.0 files written
  before `dirs.ctime`, `files.ctime` and `files.nlink` took NULL declare
  them), none with a default and none generated, and the primary key the writer declares
  (`schema.sql`): `id` is the `INTEGER PRIMARY KEY`, the rowid, of `dirs`,
  `files` and `shared_members`. A column a file adds must be plain and
  nullable: without a default, not generated, in no key. duscope takes each
  table's shape from SQLite's own reading of its statement (`PRAGMA
  table_xinfo`), before it reads a row.
- **Refused files.** A file is refused, with exit 5, when:
  - its schema has a virtual table, or more than 256 objects (tables, indexes,
    views and triggers together), or a row SQLite does not write: a type other
    than `table`, `index`, `view` or `trigger`, byte for byte, or a name with
    a NUL, or a table of SQLite's statistics (`sqlite_stat1`, `sqlite_stat4`,
    any name that starts `sqlite_stat`): `index_corrupt`;
  - a table departs from its shape: `index_corrupt`;
  - `scan_id` is not 12 lowercase hex digits, or `tool_version` is not a
    version: `index_corrupt`;
  - its major `index_version` is another: `index_version_mismatch`.
- **Rows out of layout.** The ids of `dirs` and `files` together run from 0
  to `n_entries - 1`, with none left out. Every directory has
  `id <= files_end <= last_id < n_entries`, and every entry other than the root
  a parent below its id. A directory's own files are the ids up to its
  `files_end`, each naming it as parent, and the subtrees of its
  subdirectories fill the ids after them, to its `last_id`. An `n_entries`
  past the highest id + 1 is refused when the file opens (`index_corrupt`). A
  row that breaks the rest never makes a verb read for ever, and a walk down
  the tree reads each entry once. A verb that reads such a row, or meets an id
  that no row holds, fails `index_corrupt`, exit 5; a verb that does not may
  answer from the rows it read, with no warning. A verb that reads the ids
  of a directory below the root as one range holds every row of `dirs` in
  them to this layout first: a directory whose `last_id` took in its later
  siblings would lend it their files. A directory the scan listed without
  entering (flag bits 10, 11 and 14) holds no rows. A verb that reads every
  row from the root as one range (`by-type`, `caches`, `export`) holds each
  row it reads to where the rows before it place it. `export` holds too that
  it read every id of its entry's subtree, the root's to `n_entries - 1`,
  and below the root, that the row after its `last_id` has its parent before
  the entry: SQLite ends a range of ids at the first key it reads past the
  range, a damaged one too, without an error. A walk holds each
  directory's children as it lists them. Each entry whose path a verb builds, and each directory on the way
  up, must lie where its parent's ids place it (each step against its
  parent's row alone). A `files` row of kind `dir` is refused. `scans --check` reads every row.
- **Names and the root.** A name below the root that would name another
  entry joined to a path (empty, `.` or `..`, or holding a `/`) is refused
  where a verb reads it, as `import` refuses it; `scan_errors` names too. A
  name holding a NUL, which no listing returns either, is read as stored and
  makes a path no system call takes whole; `scans --check` refuses it.
  `scan_meta.root` must be absolute, with no NUL and no `..` component, or
  the file is refused when it opens; a `.` component, which v0.4.0 kept in
  an imported root as the file gave it, is read as the directory it names.
- **What the rows add up to.** `scans --check` also holds each directory's
  `cum_apparent`, `cum_allocated`, `cum_du_compatible`, `n_files`, `n_dirs`,
  `max_mtime` and `depth` to the rows of its subtree, by the
  [accounting](#accounting) above (and the sizes' rule past 2⁶⁴ − 1),
  `type_stats` to the files, each file's `kind` to those listed under
  [`files`](#files), and its `ext` to its name's, every name
  below the root to one without a NUL, each
  `hardlinks` and `clones` row's `first_id` to the lowest of its members in
  `shared_members` (and `seen` to their count), each file a later link
  (flag bit 12) or charged none of its bytes to a later member of a group
  whose first member comes before it, each size to one not negative, each
  file's `charged` to 0 or 1, each directory's `errors` to NULL or an error
  number, and each `scan_errors` row to a directory and a name without a NUL.
  Another verb trusts them as stored, but for these. A verb that reads a
  file's entry refuses a negative size in its row and a `charged` other than 0
  or 1. `explain` refuses an `errors` that is no error number in the row of
  the directory it is given, and `clean` in one below it too. `clean` holds
  the totals of a directory it prices from the scan to that directory's rows,
  and those rows to the same rules. `export` and `query` give what is stored,
  and `by-type` adds it up where it reads the entries of its examples alone:
  with no filter and no `--sort mtime`, by allocated size.
  A directory the excludes kept the
  scan out of counts nothing in those totals ([Excluded
  directories](#accounting)), as every file duscope opens records
  (`index_version` 2.2 and later): one that counts its own size is
  refused, from the first such row. A 2.0 or 2.1 file, which may count it
  either way, is of another major and refused before a row of it is read
  ([Compatibility](#compatibility)), its `index_version` edited or not.

A scan whose `started_at` or `finished_at` lies more than an hour after now
is never taken as the latest scan of a path, and `scans --prune` removes it.

A program that writes index files for duscope to read keeps within these.

## Changelog

### 3.0

What `unaccounted_bytes` stores changed on Linux, so the major changed: it
is the volume's used bytes the scan did not find, as the key says, where
2.x counted the volume's size less its free space as used, and so the
blocks a filesystem holds back for root (5 % of an ext4 volume by
default) among the bytes not found. A 2.x file's figure on a fresh 1 GiB
ext4 volume is 67 MiB where a 3.0 file's is one block.

`scan_volumes` has a column more, `used_bytes`, the figure that one comes
from: what each volume's filesystem counts as used, its blocks held back
for root counted free. On macOS a 3.0 file gives the volumes of one APFS
container the container's size, free space and used bytes as the scan
first read them; in a 2.x file each was read when the scan met it, and
where they differ `unaccounted_bytes` counts the bytes found on the later
ones (the Data volume of a scan of `/`) as not found.

A reader of 2.x (v0.4.x and the releases before it) refuses a 3.0 file,
and duscope refuses a 2.x file named by `--scan`, each with the hint to
scan again (`index_version_mismatch`, exit 5): the releases before 3.0
cannot read what this one saves, and the scans they saved are scanned
again. `latest` passes over a 2.x file; `scans` counts them, and `scans
--prune` removes them. Builds of `main` before 3.0 wrote `used_bytes` and
the new figure in files marked 2.2, which duscope refuses with the rest of
2.x.

Three keys of `options` are new, each written only where a file the options
name has a path that is not UTF-8 ([`scan_meta` keys](#scan_meta-keys)):
`exclude_files_raw`, `ignore_files_raw` and `caches_extra_raw`, the bytes of
`exclude_files`, `ignore_files` and `caches_extra`, whose text names no file
then. A rescan reads each file by them. A scan saved by a build of `main`
before them holds the text alone, and its rescan fails `usage` naming a file
that is not there, as before. One more, `option_file_sha256`, holds the
SHA-256 of each file the options name, beside its stamp in `option_files`,
but of none named as a descriptor (`/dev/stdin`), whose scan answers no list
verb and no `scan --reuse`, and whose incremental rescan reads the tree whole.
A scan saved by a build of `main` before it, whose options name a file,
answers no list verb and no `scan --reuse`, and its incremental rescan reads
the tree whole, once.

An import holds only what its file held ([`scan_meta` keys](#scan_meta-keys)).
`dirs.ctime`, `files.ctime` and `files.nlink` take NULL: an import stores
no change time, where 2.x stored its modification time as one, and no link
count its file does not give, where 2.x stored 2 for ncdu 1's `hlnkc`. Two
`scan_meta` keys are new: `times_absent`, 1 for an import whose file left
out a modification time, which every age question then refuses, and
`size_measure`, the one size a `.gpscan` held, which it is now saved in
(2.x saved a logical one as allocated bytes). An import keeps the owners
and modes its file gives (ncdu's `-e`), its `attrs` still `basic`. A 3.0
file saved by a build of `main` before them declares the three columns
`NOT NULL` and lacks the two keys: it opens, as a scan whose source left
nothing out and held both sizes.

`scan_volumes.atime_updates` is new: how reads move each volume's access
times, which `stale --atime` and `atime_unreliable` read. A volume whose sizes
the scan did not read holds NULL `total_bytes`, `free_bytes` and `used_bytes`,
where a scan saved before wrote 0 for the first two. On macOS a mount point
carries bit 6 (`mount_root`), as on Linux, and `options` names `strictatime`.
A scan saved by a build of `main` before them has no `atime_updates` column,
which reads as NULL, holds 0 sizes for an unread volume, and, on macOS, lacks
`strictatime` and bit 6; a volume still starts at each of its mount points,
on a device of its own.

`dirs` has a column more, `vanished`: each directory's count of the entries
that were gone before the scan could read them, whose sum is
`scan_meta.vanished_count`, so that a read below the root counts those
within it. An import writes NULL, its file keeping no such count. A 3.0
file saved by a build of `main` before the column lacks it: it opens, and a
read below its root counts the whole scan's, as before.

### 2.2

Written by builds of `main` between v0.4.1 and 3.0; no release wrote it.

A directory the excludes kept the scan out of (flag bit 10, 11 or 13)
counted nothing in its totals from 2.2 on: its `cum_apparent`,
`cum_allocated` and `cum_du_compatible` were 0, and its parents' left it
out, as `du --exclude` leaves it out whole. Its row kept its own
`apparent` and `allocated`. 3.0 keeps the rule ([Accounting](#accounting)).

In a 2.0 or 2.1 file that a release wrote, such a directory counted its
own size in those totals. Builds of `main` before 2.2 may have written
2.1 files that counted nothing, so a 2.0 or 2.1 file did not say which it
held. The builds that wrote 2.2 held a 2.2 file to counting nothing from
its first row, and a 2.0 or 2.1 file to one of the two throughout,
settled by the first excluded directory whose totals differed under the
two. Their `explain`'s `freeable_now_bytes` and `clean`'s plan added an
excluded directory's own blocks back where a total left them out, so
either priced alike.

Four keys of `options` were new, each written where it applies
([`scan_meta` keys](#scan_meta-keys)): `exclude_dialect`, how the scan read
an exclude pattern ending in `/`, and `full_read_started_at`,
`option_files` and `path_ctimes`, what the next incremental rescan checks
the scan against. 3.0 keeps them.

A reader of 2.0 or 2.1 opened a 2.2 file and read its totals as stored:
each excluded directory's own size was left out of them. The four keys were
options it did not know, so v0.4.0's `scan --reuse` and list verbs took a
scan that held one for a scan of other options. Builds of `main` before
2.2 may have written the keys in files marked 2.1, where the builds that
wrote 2.2 read them as in a 2.2 file.

duscope refuses every 2.x file since 3.0 ([3.0](#30)), so what this entry
says of reading one is how the builds and releases before it read them.

### 2.1

Written from v0.3.0. Flag bit 13 (`skipped_containers`), with the `options`
key `skip_containers` and the directories it leaves out counted in
`excluded_count`; flag bit 14 (`automount`), with the index `dirs_automount`. A
reader of 2.0 opens a 2.1 file and reads a directory with bit 13 as excluded,
since bit 10 is set beside it, and one with bit 14 as an empty directory.
Builds of `main` between v0.2.0 and v0.3.0 wrote both bits, and the index, in
files marked 2.0; a reader reads those as it reads 2.1.

### 2.0

The first version, written from the first release that saves indexes.

No reader relies on a secondary index ([Compatibility](#compatibility)).
Files written before duscope dropped two others also hold `dirs_cum_allocated`
(`dirs (cum_allocated DESC)`) and `files_mtime` (`files (mtime)`), which no
query read. They are still 2.0 and answer every query the same; only a
hand-written query may run slower without them.
