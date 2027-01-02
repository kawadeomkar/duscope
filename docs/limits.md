# Limits

What duscope cannot measure, or measures only within bounds, and why; with what
to do where something can be done. Some limits come from the operating systems
and hold for any disk-usage tool; the others are limits of duscope as it is
built. The warnings named here are explained in
[troubleshooting.md](troubleshooting.md). Where duscope differs from what a
`du` user expects (`-x` inside a macOS volume group and on Linux, hard links
charged outside a path, `--follow-symlinks`, `--exclude-caches` markers,
patterns and case), see CAVEATS in `duscope man`.

## Shared blocks

### A hard link charged outside the path

A file with several hard links counts once in a scan, at the link the scan
meets first in its own order: names sorted bytewise, a directory's files before
its subdirectories. Every total above that link holds the file's bytes, and a
directory that holds only later links of it holds none of them. So `summary`'s
`allocated_bytes` and `du_compatible_bytes` for a path are its share of the
scan of the root, as on the path's line in one `du` run over the root, and not
what `du -s` counts when run on the path alone:

```
$ mkdir -p t/a t/b && head -c 1048576 /dev/zero > t/a/f && ln t/a/f t/b/f
$ du -sk t/b          # alone: the file counts here
1024    t/b
$ du -k t             # one run over t: charged to t/a/f
1024    t/a
0       t/b
1024    t
```

(On APFS, where a directory allocates no blocks of its own; on ext4 each line
adds 4 for each directory.) `duscope summary t/b` after a scan of `t` gives
what the second `du` prints for `t/b`. `du` charges a file to the link it meets first in
the order the directories list their names, which need not be the scan's, so on
another tree the two may charge different links; the root's total is the same
either way. A scan of `t/b` itself counts the file there. A file's own
`summary` counts it in full, and `explain` says what deleting a path frees,
links that keep the data elsewhere left out.

### `stale` and `top --files` list each hard link at the file's full size

`stale` and `top --files` list files by name, and a file with several hard
links has several: each link the scan found is a row of its own, at the file's
full size. The rows of one file so add up to more than it takes on disk: two
links of a file of 1 GiB are two rows of 1 GiB, where `summary` counts 1 GiB
once. In `--json` each link but the one the scan charged is flagged
`uncharged`, and `explain` on a path says what deleting it frees, links that
keep the data elsewhere left out.

### A folder with several hard links (HFS+, macOS)

HFS+ lets a folder have more than one hard link, and Time Machine's backups on
an HFS+ disk (`Backups.backupdb`) link each folder that did not change since
the backup before. A scan reads such a folder once, through its first link in
the scan's order (names sorted bytewise, a folder before what it holds), and
lists each other link without entering it, as a folder of no bytes that holds
nothing; so the totals count the folder once, as `du` does. A link the scan
would not enter (an exclude, `--exclude-caches`, `--skip-containers`, a mount
it does not cross) is not the first: the next link is read. Without
`--follow-symlinks`, which link is read, and every total, are the same on every
run and at every thread count, and a rescan reads them as a full scan does.
`--provider fallback` reads `stat`, which gives no folder's link count, so with
it each link is read and counted. Under `--follow-symlinks` a symbolic link to
such a folder is a way to it, not one of its links: the folder may be read
through it, when it comes first, and is still counted once. Which link reads
the folder, and so which folders' totals hold it, can then differ from one scan
to the next, as the path that reads a followed directory can ([`--follow-symlinks`
reads each linked directory once](#--follow-symlinks-reads-each-linked-directory-once));
the root's total does not.

A folder is read only once no link the scan has yet to meet can come before
its first one, so a folder whose other links lie outside the scanned path waits
until the rest of the tree is read, and such folders are then read one after
another. So scanning one backup alone, each of whose unchanged folders has its
other links in other backups, takes longer than scanning the backups together,
where those folders are read side by side.

The saved scan does not mark the links it listed, nor say which link it read:
`top`, `tree`, `summary`, `query` and the exports show a later link as an empty
folder, the treemap draws nothing for it, and `explain` of the link that was
read says that deleting it frees the folder's bytes, though its other links
keep them. `clean` refuses an item that is, or holds, a folder with more than
one link (`hard_linked_folder`), for the Trash and for `--permanent` alike:
moving one link frees nothing, and `--permanent`, which empties a folder before
it removes it, would empty it under every link.

An HFS+ folder holds no blocks of its own (it lives in the volume's catalog),
so it counts 0 bytes on disk, as `stat` and `du` give it.

### APFS clones written to since they were cloned

duscope counts an APFS clone once, by default: files that share all their
blocks under one clone id are charged to one of them, and the others count
nothing. `--no-clones` counts each in full, as `du` does, and `summary`'s
`du_compatible_bytes` gives that figure either way.

A clone written to since it was cloned has blocks of its own and still shares
the rest, and APFS says only that such a file may share blocks, not which.
duscope counts it in full and marks every directory above it as an upper
bound: the `upper_bound` warning, the `upper_bound` flag on those rows, and
`freeable_kind: upper_bound` from `explain`. Deleting the file frees its own
blocks, somewhere between nothing and its size.

### Reflinks on Linux

Linux filesystems report no clone ids, so a scan counts every reflinked copy
(`cp --reflink`, deduplicated ranges, and on btrfs the extents a file shares
with a snapshot) in full, as `du` does. Nothing marks such totals as upper
bounds: on btrfs and XFS a total can be larger than the space its files take,
with no warning. `--clones` on Linux only adds the warning `clones_unavailable`.
For the same reason `explain` without `--extents` calls what deleting a
reflinked file frees `exact`, at confidence `high`: the scan has no clone ids to
say otherwise, and `explain --extents` measures it.

`duscope explain --clones PATH` measures the sharing where it matters: it opens
each file under the path read-only for its extent map (FIEMAP), without reading
the file, and takes the shared bytes off what deleting the path frees, as a
lower bound. The map says that an extent is shared, not with which file.

On a directory, `explain --clones` refuses a damaged saved scan only where the
damage lies in the rows it reads: on Linux it reads the row of each file under
the directory, so the damage fails with `index_corrupt` (exit 5), while on
macOS, which reads no extent map, it stops at the first file, so the same scan
can be answered.

### Snapshots

Deleting a file frees nothing that a snapshot still holds, and duscope reads
the live tree, never the snapshots: what `explain` and `clean` report a deletion
frees is the file's bytes on the volume, and the free space can grow by less
until the snapshots holding it go.

- **Time Machine, macOS.** Time Machine takes a local snapshot of the startup
  disk about every hour and keeps each for 24 hours, and one of the last
  successful backup until its space is needed; it deletes snapshots sooner when
  the space is needed for other things. `tmutil listlocalsnapshots /` lists
  them, and `tmutil deletelocalsnapshots` removes them.
- **btrfs and ZFS, Linux.** A snapshot keeps every block it shares until the
  snapshot is deleted. For each ZFS dataset under the path, `summary` gives its
  `referenced_bytes`, not the space its snapshots use (`usedbysnapshots`),
  which takes the pool's own statistics that `zfs list` reports and duscope does
  not read.

## Access

### Full Disk Access is a heuristic (macOS)

macOS has no API that tells a process whether it has Full Disk Access. Before a
scan whose walk reaches your `~/Library`, duscope tries to open
`~/Library/Mail` and `~/Library/Safari`, and warns `full_disk_access_missing`
when the privacy protections refuse both. So:

- When either folder is missing, or opens, there is no warning, whatever the
  grant.
- Only the home in `HOME` is probed: a scan that does not reach your own
  `~/Library` (another user's home alone, say) gives no warning.
- The warning comes with the scan that probed; a saved scan read later does not
  repeat it.

Whatever the probe says, every folder macOS refuses is counted as unreadable,
and `partial_read` reports it. The grant belongs to the app that runs duscope
(a terminal app, an editor's terminal, the client that starts `duscope mcp`),
never to duscope.

### Folders no process may read (macOS)

Some folders macOS keeps from every process but its own, root included (its
data vaults). A scan counts them as unreadable (`partial_read`), and their
bytes are not in the totals.

### A folder that may be searched but not read, on macOS 11 and 12

Where duscope holds what it reads or removes through descriptors (the root of
a `scan` or `rescan`, `clean`'s items, `scans --prune`, and what an MCP tool
call reads of the tree), it opens each directory on the way to it from `/`, one
at a time, without following a link. On Linux (`O_PATH`) and on macOS 13 and
later (`O_SEARCH`) that open needs only the permission to search the directory,
as a lookup by path does. (The walk below a held root opens a directory past
the descriptors it keeps by its path in one open that follows no link, which
needs only search permission on the way on every macOS duscope runs on.) macOS 11 and 12 have no such open: their kernel takes `O_SEARCH`'s
bit as no flag at all and opens the directory to read it. So on those systems a
directory on the way that may be searched but not read (mode `0711`, another
user's) stops each of them below it: a `scan` or `rescan` of a root below it
fails (`permission_denied`) and saves nothing, `clean` cannot plan an item
there (`permission_denied`), to the Trash or with `--permanent`,
`scans --prune` fails with `io_error`, and neither removes anything; and a tool
call reads nothing below it: the call fails, or leaves the fact it would have
read unread.

### `~/Library/Containers` can be slow (macOS)

Since macOS 14, reading `~/Library/Containers` and `~/Library/Group Containers`
can take minutes, a cost of the system's access checks on app containers that
duscope cannot avoid while it reads them. `--skip-containers` lists the two
folders without entering them: their bytes are then left out of the totals,
and `scan.excluded` names them with the reason `skipped_containers`.

## Change history

### FSEvents history is advisory (macOS rescans)

On macOS, `rescan` reads again only the directories the volume's FSEvents
history reports changed since the saved scan. macOS keeps that history for a
time it does not document, and says nothing when the history no longer reaches
back to a given point. So duscope checks the history before it trusts it, and
again before it saves. A check that fails makes it read the whole tree, and
`scan.fallback_reason` names the check; for a volume mounted below the scan's
root, it reads that volume's part whole instead and records no reason. The
checks:

- `index_too_old`: the tree was last read whole longer ago than `--max-age`
  (7 days by default), or the saved scan, taken with `--attrs full`, was itself
  an incremental rescan. A rescan that reads only what the history reports
  carries on the time of the last full read, so a chain of them is read whole
  again once that time is `--max-age` old; a saved scan that records no such
  time is measured from its own start.
- `volume_changed`: a volume's history is not the one the scan recorded
  (another device, another FSEvents database), or the scan recorded none.
- `fsevents_disabled`: logging is off on the volume (`.fseventsd/no_log`), or
  the volume is not APFS. The history of a FAT or exFAT volume, whose coarse
  times need not change when a directory's entries do, of an HFS+ volume, whose
  times are whole seconds, so that a directory put in another's place within a
  second passes for it, and of a network volume, which holds none of the
  changes other machines make, is never used.
- `history_gone`: the history cannot stand in for the scan: the system is
  another build (an update of macOS makes the next rescan a full one), the
  event ids went back or wrapped, the volume was mounted again since, the
  history was not read to its end within 30 seconds under `--incremental`
  (each place the scan entered a volume has its own 30 seconds), the scan
  followed symbolic links, the mount table could not be read, or the scan
  entered its root's volume at more than
  64 directories, or its volumes at more than 256 in all, the most whose
  histories are replayed (a volume below the root past 64 is read whole).
- `events_dropped`: FSEvents dropped events since the scan.
- `too_many_changes`: the history reports more than 15% of the scan's
  directories.
- `replay_slower`: with neither `--full` nor `--incremental`, the walk is the
  cheaper read. A replay costs what the volume's history since the scan costs,
  about a second at the least whatever changed below the root, where a warm
  walk costs about 3.5 µs an entry: a saved scan of fewer than about 300,000
  entries is read whole, and the replays are given up for the walk once they
  have run, together, twice the saved scan's own duration (an incremental
  rescan's counts its replays) or 30 seconds, whichever is less. `--incremental` replays whatever it costs.
- `options_changed`: another version of duscope took the saved scan, or a file
  its options name (`--exclude-from`, `--ignore-from`, the configuration's
  cache rules) is not the one the scan read: another device, inode or
  status-change time, which a file moved or copied into its place with an older
  modification time also changes; or other bytes than the scan built its
  patterns from, which a file holds under the same stamp when written again
  within the tick of its status-change time (a few milliseconds on Linux
  before 6.13, a second on HFS+), and on FAT and exFAT, whose status-change
  time is the modification time, whenever an edit puts its times back
  (`touch -r`): there the bytes alone tell the edit. A saved scan that
  recorded no stamp or no digest for such a file is not rescanned from the
  history, nor is one whose options name a descriptor of the process
  (`/dev/stdin`, `/dev/fd/N`, `/proc/self/fd/N`, or a link to one, as
  `--exclude-from /dev/stdin < FILE` names it), whose bytes are another
  run's in each run, nor one whose options name
  two files whose paths differ only in bytes that are not UTF-8, which it
  records under one text. On either platform, the list verbs and `scan
  --reuse` hold a saved scan to the same check of its files: one whose file
  changed, or that names a descriptor, answers neither, and they scan the
  tree afresh. One command reads each file once, however many flags name
  it and whichever of its checks and scans reads it first, so a descriptor's
  bytes, which macOS gives only once, reach the scan.
- `post_check_failed`: the root, or a volume's mount point below it, is no
  longer the directory the scan read; or, before saving, it reads again 1% of
  the directories it took from the saved scan (at least 1,000, or all of them
  when there are fewer), and every file it took that shares its blocks or its
  inode, and one of them changed where the history reports no change.

FSEvents reports the directories whose entries changed. A directory renamed
away and back between two scans leaves no record of what changed inside it while
it was away, and a rename moves none of its times but its status-change time.
So an incremental rescan reads whole each directory whose status-change time
moved below a directory whose entries the history reports, and each one it
reaches on the way to another change whose status-change time moved where the
history reports neither its entries nor its parent's: renamed away and back
after the rescan read the history. The history of the
startup disk's volumes may hold nothing above the root, so a scan also records
the status-change times of the root and of each directory above it up to its
volume's root: where two of them next to each other both moved, one may have
been renamed away and back, and the rescan reads the whole tree. The cost: a
tree is read whole where any two directories next to each other on that path
both changed since the scan, as the root and its parent, or a project
directory and the home directory it is in, often do.

Mounting a volume on a directory, or unmounting one, changes no directory the
history records: the directory it covers keeps its times, and so does the one
that holds it. So an incremental rescan reads the system's mount table once,
while it plans, unless it reads the tree whole, and reads whole each mount
point below the root where the saved scan did not hold the volume mounted
there now (one mounted since, on a directory the scan read), and each place
below the root where the scan crossed onto a volume the table no longer lists
mounted there, whether or not it is mounted elsewhere. The cost: a volume the
scan entered, where it is still mounted, costs nothing; one it did not enter
(`-x`, a network volume, a system one it only lists) costs the listings of the
directories above it, from the root down, at each rescan, as the table cannot
tell it from another volume given its device number since; two mounts stacked
on one directory, of which the table does not say which is seen, cost those
listings and the volume's read at each rescan.

FSEvents records a change to a file's contents when the file is closed, not as
it is written, so a file that grows while its writer holds it open (a virtual
machine's disk, a database, a log, a download) is in none of its reports. So an
incremental rescan also reads again, whatever the history reports, the
directory of each entry of a volatile set, which `scan.volatile_count` counts:

- the files a process of the scanning user, or of any user for a rescan run
  as root, holds open for writing below the root at a path of at most 4,095
  bytes, which libproc lists without opening them;
- the saved scan's entries whose modification or status-change time lies
  within four hours before its start, or after it;
- the files the saved scan recorded as sparse.

What it cannot see: on the startup disk's Data volume, changes made from
recoveryOS or another system between a shutdown and the next startup (CAVEATS
in `duscope man`); a file idle for four hours before the saved scan that
another user's process holds open for writing, opened before the scan or since,
which is in neither the history nor the volatile set, and keeps its saved size
until it is closed; a file written through a memory mapping its process keeps
after closing the file, which keeps its saved times until the mapping goes; a
hole punched in a file (`fcntl(F_PUNCHHOLE)`) by a process that writes nothing
else to it, which keeps the file's saved allocated size and flags; and a
directory whose own entries the history reports, renamed away and back during
the rescan with something changed two or more levels below it meanwhile, which
is listed rather than read whole, so what lies below it keeps its saved rows.
Each lasts at most until the tree is next read whole, which `--max-age` bounds.
FSEvents records no reads either, so a rescan of a scan
taken with `--attrs full` keeps the access times that scan read for what it
takes from it, and `stale --atime` judges those files by the times read then.
`duscope rescan --full` always reads the whole tree.

### A Linux rescan reads the whole tree

Linux keeps no persistent change history, so `rescan` there scans the whole
tree again with the saved scan's options, and `rescan --incremental` fails with
`not_available`. `duscope diff OLD latest --under ROOT`, with `OLD` the saved
scan's id and `ROOT` its root, then shows what changed: without `--under`,
`latest` is the newest scan that holds the working directory.

### `scans --check` sees structure, not contents

`duscope scans --check` compares each directory's modification and change times
with the scan's. An entry added, removed or renamed in a directory, or a change
to the directory itself (its mode, owner or links), makes the scan stale
(`index_stale`), and so does a directory changed while the scan ran, or in the
two seconds before it began or after it ended (the coarsest times a filesystem
keeps, and a clock a little off), whatever it reads now. A file written in
place under an unchanged directory does not.

The index directory and everything under it are left out, since every save
writes there: by its own path, and where the scan's root is another path to it
or to a directory above it (on Linux a bind mount of the tree, on macOS the
tree's `/System/Volumes/Data/...` path), by the root's path too. The scan's root
never is. A root above the point where the other path joins, such as
`/System/Volumes/Data` itself or a directory above a bind mount, reaches the
index directory by a path that is not left out, so a scan of it still checks
stale after any save into that directory. The first save into an index directory
that does not exist yet creates it, which changes its parent: where the scanned
tree holds that parent, that one scan checks stale.

## Links

### `--follow-symlinks` reads each linked directory once

Under `--follow-symlinks` the scan reads a directory it reaches through links
once, however many links lead to it, as GNU `du -L` counts it once: a second
link to a directory already reached through a link stays a link, and below a
followed link a directory already reached through another link is left out. A
link that an exclude leaves out, or that leads to a mount the scan keeps out of,
doesn't count as reaching it. So a tree of links costs no more than the
directories it leads to; following every link would read a directory once per
path to it, 2^n times at the bottom of n levels of two links each. BSD `du -L`
(macOS) does follow every link: over a 60 KiB directory below 14 levels of two
links each, `du -skL` prints 983040 where GNU `du -skL` and duscope count 60
KiB. Which of the links reads a directory depends on the order the scan meets
them in, which can differ from one scan to the next.

Two cases still count twice, where GNU `du -L` counts once:

- A link to a directory of the scanned tree reads what it leads to beside the
  tree's own copy, which is read where it lies.
- A link to a file counts the file at the link and the file itself where it
  lies, unless the file has several hard links, which count once.

## Size and memory

### The whole tree is held in memory

A scan holds every entry in memory until the walk is over and the index is
written: a 48-byte record per entry and another per directory, beside every name
and the smaller tables. On the benchmark trees
([bench/README.md](../bench/README.md): 500,000 and 1,000,000 entries, their
names short), a scan's peak memory was 88 to 103 bytes per entry, and 115 to 131
with `--attrs full`; one that saved its scan peaked at 87 to 116, and 116 to 144
with `--attrs full` (a release build on Linux x86_64 with glibc's allocator,
three runs of each, within 4% of one another). The Linux archives and `.deb`
packages allocate with mimalloc on musl, and the macOS binaries with the
system's allocator: neither was measured here, and each allocator keeps memory
its own way, so their peaks may differ from these. Longer names take more.
Nothing streams entries into the index during the walk, so a tree too large for
the machine's memory cannot be scanned in one piece. Scan its parts one at a
time, or leave large subtrees out of the scan with `duscope scan --exclude` or
`-x`. (On the list verbs, `--exclude` leaves rows out of the answer, not
directories out of the scan.)

### A saved scan's size on disk

A saved scan's file took 62 to 92 bytes per entry on the same trees, and 85
to 116 with `--attrs full`. While the file is written, SQLite may sort its
indexes' keys through temporary files, which need room in `SQLITE_TMPDIR`,
`TMPDIR` or `/var/tmp` ([index-format.md](index-format.md#indexes) says
which, and what they hold).

### At most 4 GiB of names

The names of a scan's entries are stored together, and their total cannot pass
4 GiB; nor can a scan hold more than about 4.3 billion entries. A larger tree
makes the scan fail with `io_error` ("the scan is too large for the arena: the
names fill 4 GiB") once its walk is over, and nothing is saved. With names of 20
bytes on average, the names fill 4 GiB at about 200 million entries.

### Open folders and the descriptor limit

A scan raises the process's soft limit on open files to its hard limit, or to
65,536 when the hard limit is higher, or to 10,240 where the system refuses
that (macOS refuses more than its per-process maximum), and keeps at most
1,024 folders open while their subfolders are read, or half the soft limit
when that is less; a folder opened past that is not kept, and its subfolders
are opened by their paths. An open refused because the process or the system
has no descriptor left waits for one to free up, about 2 seconds in all; past
that the folder is recorded as unreadable, with that error (`EMFILE` or
`ENFILE`), and the scan warns `partial_read`. A folder may be opened again to
read its entries in batches of up to 1,024 (on Linux those past its first
1,024): where such an open fails so, the batch's entries are recorded as
unreadable, not the folder.

### Apparent sizes count each folder's own size

A directory's `apparent_bytes`, and the totals `--size apparent` shows,
hold each folder's own size beside its contents', as Apple's `du -A` and
GNU `du --apparent-size` before coreutils 9.2 count it. GNU coreutils 9.2
and later (Ubuntu 24.04 has 9.4) count a directory as 0, so their totals are
less than duscope's by the folders' own sizes, 4 KiB or more each on ext4.

### Fixed limits on input

Some inputs have a fixed limit, so that a client or a file cannot make duscope
hold or do without bound; they are listed in
[SECURITY.md](../SECURITY.md#limits-on-memory-and-time), and the MCP server's
in [mcp.md](mcp.md#limits). Among them: an MCP message of at most 1 MiB,
131,072 JSON values and 65,536 JSON objects; at most 64 requests, or 32 MiB
of them, waiting behind the running call, past
which a request is answered `-31000` ("the server is busy"); a statement of
`query --sql` within its `--timeout` (5 seconds by default, 60 at most) and
256 MiB of SQLite's heap, its answer (rows, column names and the statement)
within 16 MiB as JSON writes it; and a compressed file `import` reads, 1 GiB
once decompressed, whose tree holds at most 8,388,608 entries and no
directory more than 4,096 levels below its root: an entry for each 128 bytes
of the cap and a level for each 256 KiB, past which it is refused with
`usage` (exit 2) as it is read. Read from a pipe, or from anything else that
is not a regular file, an import is held to the same, compressed or not:
1 GiB read, and that tree. A regular file `import` reads that is not
compressed is held to its size alone, and a tree past those limits imports
from one. A scan has no such limit: nothing stops it at a depth, nor short
of the entries the arena holds (above). It records a depth of at most
65,535: a directory deeper than that, past any path the systems can name,
is saved at depth 65,535 ([index-format.md](index-format.md#dirs)). The
time a chain of very deep directories takes grows with its depth on Linux,
as `du -s`'s does, and faster than its depth on macOS, whose kernel takes
longer to open a directory the deeper it lies.

A time is kept as signed nanoseconds since 1970 in 64 bits, which hold
1677-09-21T00:12:43Z to 2262-04-11T23:47:16Z. A time outside them, which a
filesystem or an imported file can hold, is saved as the nearer of the two,
as a scan reads it and as `import` reads it.

`clean` reads each item through the folder that holds it, and takes that
folder's path only up to 4,096 bytes: an item in a folder with a longer path
fails the whole plan before anything moves, with `io_error` (exit 1, not
retryable: "a path past the 4096 bytes a checked read descends"), its hint
naming the limits. The item's own name may take the path past 4,096 bytes.

A name in a file `import` reads takes at most 1 KiB, and the tree's root at
most 4 KiB of path, as the file gives it and once a relative one is joined to
the working directory: the most a saved scan's reader takes. A file with a
longer one is refused with `usage` (exit 2) before anything is saved. No
string of an ncdu or gdu file is held past 4 KiB and one character as it is
read, whatever its escapes: past that it is counted, not kept. In a `.gpscan`,
one tag with its attributes, comment or text takes at most 2 MiB, and an
element's name at most 256 bytes; a file past either is refused with `usage`.

A pattern in gitignore syntax holds at most 8 `**` as git's matcher reads
them: a run of `*` that begins the pattern or follows a `/`, and ends it or
comes before a `/`; in a pattern holding `[:`, every run of two or more `*`.
Its line holds at most 4,096 bytes as written, a negation's `!`, an escape's
`\` and trailing blanks counted, its line ending not. And it holds no class
member `[` followed by `:` that opens no named class: one whose next `]` comes
at once (`[[:]`) or after a byte other than `:` (`[a[:digit]]`). The class is
read as git's matcher, as duscope uses it, reads it: a class whose first
member is `:` (`[:a]`) holds no such `[`, nor does a range that ends at `[`
(`[a-[:]`), and an escaped member is read both as the start of a range and as
not, as the matcher reads it either way. Each `**` may double the time one
match takes, the rest of the pattern adds to it in proportion to its length,
and such a `[:` makes the matcher read the rest of the pattern again from
offsets that double each time, and answer otherwise than git; git takes any
number and any length, and reads such a `[` as a member of its class. The caps
cover each line of an `--ignore-from` file and, for `explain`, each line of a
`.gitignore`, `info/exclude` and git's excludes file. An `--exclude`,
`--exclude-from` or `[excludes]` pattern is a glob, one ending in `/`
included ([rules.md](rules.md#exclude-patterns)), under the limits on globs
below. Past any of the caps a scan fails with `usage` (exit 2) before it reads
the tree, and so does a `rescan` whose saved scan names a file that now holds
such a line, saving nothing; `explain`'s git lookup fails, which its answer
reports as low confidence: from a shell it names the line and the cap, in a
tool call it says only that the file holds a pattern past these caps, the same
for every line, cap and file. One match of a pattern within them takes time
in proportion to the path's length: over a path of 4,096 bytes, up to about
7 ms on arm64 macOS (an 18-core Mac) and 25 ms on Linux x86_64 (a 6-vCPU VM,
whose times varied by up to 1.8 times with its host's load) for short lines
of 8 `**`, and up to about 2 s and 8 s for the costliest lines of 4,096 bytes
found, in a search of about a million shapes and a timing of each kind of
class member with case folding and without. A scan tries its `--ignore-from`
lines one at a time. `explain`'s lookup does too, and once its tool call is
stopped tries no more: the next call waits for one match at most, of the path
`explain` was given, at most 4,096 bytes: up to one match of the costliest
accepted line, about 2 s on arm64 macOS and 8 s on Linux x86_64. A call's scan
matches no pattern of this syntax.

## Filesystems

### Linux 5.10 and later

duscope supports Linux 5.10 and later; it checks no version. A scan reads
mounts by two answers `statx` gives from 5.8, each entry's mount id and the
mark on a mount's root, and finds each folder's mount in the mount table
(`/proc/self/mountinfo`) by that id.

Linux 5.4 to 5.9 are not supported. duscope runs there and keeps its code
for kernels before 5.8, where a scan finds each folder's mount by the
folder's path in the table, the longest mount point that path starts with,
but no release is tested on them, and before 5.8 some answers are known to
be wrong:

- A filesystem mounted below the scan's root is still left out under `-x`,
  or entered or not by its class, with its row in `scan.volumes`, but the
  index does not record it as a mount: `summary` gives the volumes below the
  root 0 bytes and counts their bytes in the volume around them.
- Under `--follow-symlinks`, a link to a folder inside a mount, not to the
  mount's root, is not classed by that mount: a kernel filesystem such as
  `/proc` is entered, and a network one without `--include-network`.
- A bind mount of a folder of the same filesystem, made during the scan, has
  the device of the mount around it, and is read as part of that mount.

What else those kernels lack is said where it matters: [Automount points
(Linux)](#automount-points-linux), [Filesystems whose inode numbers are not
stable](#filesystems-whose-inode-numbers-are-not-stable) and [What a tool
reads of the tree, it reads through
descriptors](#what-a-tool-reads-of-the-tree-it-reads-through-descriptors).

What runs on which kernel: CI runs every change's tests on a newer kernel,
where the Linux provider's tests also read trees with `statx` answering as
Linux 5.10 to 6.7 and 6.8 to 6.9 do, and with `openat2` refused, as a
seccomp filter older than the call refuses it. Before each release the
tests, built for musl as the release binaries are, run on Linux 5.10 itself:
the scanner's as a user, and those that mount filesystems as root, all but
the HFS+ one, since Debian 11, where they run, has no tools to make HFS+
(CI reads HFS+ on its newer kernel; [the release
checklist](RELEASING.md#release-checklist), step 3).

### Automount points (Linux)

An automount point the kernel has not mounted yet (an NFS submount, debugfs's
`tracing`) is listed and not entered, since opening it would mount a
filesystem: only `--include-network` without `-x` enters it, and so mounts it.
Such a point counts in the `mounts_excluded` warning, and its row carries the
flag `automount`; it reads as an empty directory, which the scan did not
enter. It has no row in `scan.volumes`: what is mounted there, and its size,
are known only once it is mounted. A verb given the point itself does not read
it from that saved scan: it scans the point, and so mounts it, as the root of
any scan is read.

The rule holds from Linux 4.11, whose `statx` marks such a point. Before 5.13
(5.10.36 in the 5.10 series) the kernel sets the mark without vouching for it
in `stx_attributes_mask`; duscope reads it all the same, since a kernel that
does not know the mark never sets it. A point the scan enters is read when its
open gives the root of a mount on another device. Before 5.8 the kernel marks
no mount's root: there another device at the point, opened by its one name
with no link followed, is taken as the root of what the open mounted, since
nothing but what was mounted there can be.

Under `--follow-symlinks`, a symbolic link that leads to such a point mounts
it when the scan follows the link, whatever `-x` and `--include-network` say;
whether the scan then enters what was mounted follows the usual rules.

Some directories mount a filesystem when they are opened with no mark a listing
can see: the root of an autofs mount (a direct map's point), the names an
autofs mount lists (an indirect map's keys), and each snapshot in a ZFS
dataset's `.zfs/snapshot` (with `snapdir=visible`). The root of an autofs mount
is a network filesystem's, entered only with `--include-network` without `-x`.
A name in any directory on an autofs mount is opened as the directory it was
listed as, and so mounted where the map has it; what the open mounted is read
only where the scan enters such a mount: an autofs map's share with
`--include-network` without `-x`, a snapshot without `-x`. Elsewhere the name
counts as vanished (`vanished`) and is not read: a scan rooted in an indirect
map's mount without `--include-network`, or with `-x`, reports its names
vanished each time.

### Automount points (macOS)

macOS mounts its automounter's maps with autofs (`/net`, `auto_home` on
`/System/Volumes/Data/home`, a direct map's points). An autofs mount is a
network filesystem's, entered only with `--include-network` without `-x`. Its
root and the names it lists are opened as the directories they were listed
as, and so mounted; what the open mounted is read where the scan enters the
autofs mount, when it is the root of a volume on another device. Elsewhere
(a scan rooted in an autofs mount without `--include-network`, or with `-x`)
a name it mounted counts as vanished (`vanished`) and is not read.

### A scan of `/` and the Data volume (macOS)

macOS shows the two volumes of its boot volume group as one tree: the System
volume at `/`, and the Data volume mounted at `/System/Volumes/Data`, whose
folders the System volume's firmlinks show in place (`/usr/share/firmlinks`:
`/Users`, `/Applications`, `/Library`, `/private`, `/usr/local` and the
others). Each of those folders has two paths, `/Users` and
`/System/Volumes/Data/Users`, and a scan counts it once:

- A scan of `/` reads each through its firmlink, and enters the mount point
  for what the Data volume holds outside them: a staged system update
  (`macOS Install Data`), `Previous System`, `MobileSoftwareUpdate`, `sw`,
  the Spotlight and FSEvents stores. Below the mount point it lists each
  folder a firmlink leads to without entering it: there the folder shows
  empty, no bytes or files below it, as its contents count under its
  firmlink. With `-x`
  it does the same: the Data volume counts as the root's own there, where
  the group shows its volumes as one tree.
- A scan of a folder that holds the mount point but not every firmlink
  (`/System`, `/System/Volumes`) reads all of the Data volume below the mount
  point, and lists the firmlinks below the folder (`/System/Library/Caches`)
  without entering them. With `-x` it leaves the mount point out, another
  volume, and enters those firmlinks.
- A scan rooted on the Data volume, by either path, reads what lies below
  its root.

A folder listed and not entered counts its own size, as the listing reads
it, beside the same folder read by its other path. On APFS a directory
takes no blocks (`stat -f %b` reads 0 for each of the 18 folders the
firmlinks lead to on macOS 27.2), so the disk usage of a scan of `/` is
exact, and its apparent size holds those folders' own sizes twice: 11,616
bytes there.

A scan of `/` by a user who is not root counts the Data volume's
root-only folders (`.Spotlight-V100`, `.fseventsd`,
`.DocumentRevisions-V100`) as folders it could not read (`partial_read`),
and lists `/System/Volumes/Data/home`, where the automounter mounts
`auto_home`, as a network mount it does not enter (above).

A scan of `/` saved by an earlier release holds none of what the Data
volume holds outside the firmlinks. `rescan` of it reads the whole tree
again (`options_changed`), as it does any scan another release took, and
the new scan holds it.

BSD `du -x /` enters the mount point too, as the group's volumes share one
device number (`stat -f %d`), and reads each firmlinked folder by both
paths: `du -skx /usr/share/snmp /System/Volumes/Data/usr/share/snmp` counts
the folder once for each.

### Filesystems whose inode numbers are not stable

Every walk reads a directory only when its device and inode numbers are the
ones its parent's listing gave ([SECURITY.md](../SECURITY.md#4-the-scanned-tree)):
a directory swapped, moved or mounted on since it was listed is reported
vanished, not read. Some filesystems number a directory again when it leaves
the kernel's caches, so a directory can open with another number than it was
listed with though nothing changed. On these the walk reads a directory whose
number differs when it is on the device listed, was reached with no symbolic
link followed, and its name still leads to it after the open:

- Linux: FAT (`msdos`, `vfat`), exFAT, FUSE (`fuse`, `fuseblk`), an overlay
  whose mount options do not show `xino=on`, CIFS and SMB3 whose mount options
  do not show `serverino` (mounted `noserverino`, or the client gave the
  server's numbers up), VirtualBox's shared folders (`vboxsf`), and `/proc` as
  a scan's root;
- macOS: `msdos`, `exfat` and macFUSE (a type name that starts `macfuse` or
  `osxfuse`).

So on those a directory moved in at a listed name between the listing and the
open, from elsewhere on the same filesystem as the mount shows it, is read in
place of the one listed; for an overlay that is any of its layers'
filesystems, so a directory renamed into its upper layer from elsewhere on
that layer's filesystem is read too. Where the kernel gives a mount id (Linux
5.8 and later) the directory must also be on the mount listed, and not a
mount's root unless the listing read one, so a mount made at the name during
the scan is not read unless its device and inode are those of the folder
listed there; before 5.8 and on macOS, a mount of another directory of the
same volume made there is. From Linux 6.8 the mount id is never given
to another mount. From 5.8 to 6.7 it is the mount table's, which the next
mount is given as soon as it is freed: there a listed mount's root, unmounted
during the scan and replaced by a mount of another directory of the same
volume that takes the freed id, is read, on any filesystem.
An overlay that keeps its numbers without showing `xino=on` (its layers on one
filesystem, or `xino=auto` that could turn xino on) takes the same rule: its
options do not say so. Every other filesystem (ext4, XFS, btrfs, ZFS, tmpfs,
NFS, CIFS with the server's numbers, APFS, HFS+) keeps the full comparison;
one that numbers a directory again all the same gives a directory vanished
that was not, unread, and a `rescan` reads it again.

An overlay knows a directory that a lower layer also holds by the lower
directory's number, with `xino` or without. So its upper part, changed in the
upper layer beneath the mount between the listing and the open, is read as the
directory listed, under every rule. Writing into a mounted overlay's layers is
outside what the kernel defines (the kernel's overlayfs documentation,
"Changes to underlying filesystems").

A Linux listing reads a mount's root without asking its filesystem, and the
open asks it: a FUSE filesystem's root reports the number 1 until the kernel
first asks the filesystem for it (ntfs-3g, for one). A mount's root that opens
on the same device with a number other than its listing gave is read, on any
filesystem, when it is the root of the mount listed, by the mount's id: from
Linux 6.8 an id never given to another mount; from 5.8 to 6.7 the mount
table's, which the next mount is given as soon as it is freed, so a mount of
another directory of the same volume, made in the listed one's place between
the listing and the open and given its id, is read. Linux before 5.8 gives no
mount id; there such a root is read only under the rule above, on the
filesystems it names.

### `-x` keeps to the root's mount, not its device (Linux)

`-x` keeps a scan on the root's mount, where GNU `du -x` keeps it on the root's
device. On a tree with no mount below its root the two count alike; with mounts
they differ in three ways:

- A mount point the scan does not enter counts its own size, the size of the
  root of what is mounted there as the listing reads it, as BSD `du -x` counts
  it; GNU `du -x` leaves the mount point out.
- A bind mount of a directory on the root's own filesystem is a mount of its
  own, which `-x` does not enter; GNU `du -x` sees the root's device and enters
  it.
- A btrfs subvolume that is only a directory inside the root's mount is
  entered; it has a device of its own, so GNU `du -x` leaves it out.

To compare a scan with `du -x`, pick a tree with none of these below its root:
`scan.volumes` names every volume the scan met, and the saved scan's
`scan_volumes` table and the `mount_root` and `subvolume` flag bits of its rows
([index-format.md](index-format.md#flags)) tell where.

### No `--one-subvolume` (Linux)

`-x` keeps a scan on the root's mount. A btrfs subvolume or a ZFS dataset
mounted on its own is a mount, which `-x` does not enter; a btrfs subvolume
that is only a directory inside its parent's mount is not, and `-x` enters it.
No flag keeps a scan inside one subvolume. `summary` gives the bytes on each
subvolume under the path in `subvolumes[]`, and the rows of their top
directories carry the flag `subvolume`.

### overlayfs: what the Trash cannot take (Linux)

On an overlayfs mount `clean` plans files and directories as on any volume. The
Trash that takes them is the overlay's: the home Trash when the home is on the
overlay, otherwise `.Trash/<uid>` or `.Trash-<uid>` at the overlay's top. A move
to the Trash renames the item inside the overlay, and overlayfs first copies an
item that comes from a lower layer up into the upper one ([the kernel's
overlayfs documentation](https://docs.kernel.org/filesystems/overlayfs.html)).
So, for an item from a lower layer:

- What it frees is overstated, for the Trash and `--permanent` alike: the lower
  layer is read-only and keeps the item's bytes. Emptying the Trash deletes the
  copy in the upper layer, and `--permanent` leaves a whiteout there that hides
  the item. The plan's `frees_bytes` counts the item's blocks either way, and
  so does `trashed_bytes` after a move to the Trash, or `freed_bytes` after
  `--permanent` (for the Trash `freed_bytes` is 0, as on any volume).
- A file with more than one hard link is not moved the first time, unless the
  overlay is mounted with `index=on`: the copy-up makes it another inode, so the
  move is undone and the item fails `path_changed`, left where it was. It has
  been copied up by then, so running the same `clean` again on its path moves
  it; a `--from` handle still names the inode it had, so it needs a new one
  (`duscope rescan`, then `duscope explain --json`).
- A directory is moved only when the overlay is mounted with `redirect_dir=on`;
  otherwise the rename fails across the layers and the item fails
  `trash_unavailable`, left where it was.

Where the system cannot tell whether a file is the root of a mount (no mount-root
attribute from `statx` before Linux 5.8, no file handles, and no readable
`/proc/self/mountinfo`), a file of an overlay whose layers lie on other
filesystems, which reports another device than its directory, is refused as
`mount_point`.

### Paths that are not UTF-8 (Linux)

A Linux name can be any bytes, and JSON holds text. Each row's `path` and
`name` is the text with invalid bytes replaced, and `path_raw` and `name_raw`
carry the exact bytes in base64 (standard, padded) when they are not UTF-8:
decoded, they are the path to give a command on the command line. `--plain`
writes each field as people are shown it, a byte that is not UTF-8 as U+FFFD
(a list, such as `via`, as its JSON), so the exact bytes are in `--json`
alone. Some fields have no such twin and stay
lossy, among them `scan.root`, `scan.excluded[].path`, `query.path`, `via`,
`mount_point`, the commands in `next`, and the paths `scans` lists.

Over MCP such a path cannot be passed back: a tool takes a path as a JSON
string, which holds text only. The one tool that takes a handle,
`duscope_delete`, gets it from `duscope_explain`, which takes a path, and
takes the path beside it, held to the handle's byte for byte: it refuses a
handle whose path is not UTF-8 (`refused_path`). So no tool can be asked
about an entry whose path is not UTF-8. A tool can still be asked about a
directory above it whose path is.

### What "not found" counts

`summary` of a mount point gives `unaccounted_bytes`, and the viewer's facts
pane "not found": the bytes the volume's filesystem counts as used less the
bytes the scan found on it. On Linux those are `df`'s used bytes, the
volume's blocks less all its free ones. The blocks a filesystem holds back
for root (5 % of an ext2, ext3 or ext4 volume by default, and ext4's own
reserved clusters) are free blocks no ordinary user can write: they count
neither as used nor in the volume's free space (`free_bytes`, what any user
can write), so the volume's size less its free space is more than its used
bytes by them.

What is left is what the scan could not see, and what the filesystem
counts as used without a file to show for it: the bytes of files deleted
while a process holds them open, of directories the scan could not read, of
files hidden under a volume mounted over their directory, of snapshots, and
the filesystem's own metadata where it counts that as used. A fresh 1 GiB
volume holding a 1 MiB file, scanned whole as root on Linux 6.8 (each
filesystem made by its `mkfs` with no options: e2fsprogs 1.47, xfsprogs 6.6,
btrfs-progs 6.6), leaves 1 block not found on ext2 and ext4 and 10 on
ext3; XFS counts the space it sets aside for its metadata as used, 50.7 MiB
of the 1 GiB, and btrfs its metadata, kept twice, 5.8 MiB.

On macOS the volumes of one APFS container share its space: each reports
the container's size and free space, and "not found" counts the
container's used bytes, its size less its free space, less what the scan
found on all its volumes that it entered. What the container's other
volumes hold (Preboot, Recovery, VM's swap files, where the scan did not
enter them) and its own metadata are not found. A scan reads the
container's figures once, when it meets the first of its volumes, and gives
every volume of the container that reading.

A scan saved before `index_version` 3.0 counted the volume's size less its
free space as used: on Linux the blocks held back for root were among its
bytes not found (67 MiB of the 1 GiB ext4 volume above). On macOS it read
each volume of a container when it met it, and where a write came between
two of those readings, its "not found" counted the bytes found on the later
volume (the Data volume, in a scan of `/`) as not found. duscope no longer
reads such a scan: it refuses one named by `--scan` with a hint to scan
again (`index_version_mismatch`, exit 5), and `latest` passes over it
([index-format.md](index-format.md#30)).

## Saved scans

### A save never replaces a saved scan

A save builds its file under a temporary name in the index directory's
`scans` (`<id>.db.tmp-<pid>`), then gives it its name only where nothing has
that name: Linux's `renameat2` with `RENAME_NOREPLACE`, macOS's
`renameatx_np` with `RENAME_EXCL`. A scan id is 12 hex digits (48 bits), so
two scans draw one id about once in 3 × 10^11 saves into an index directory
that holds a thousand (1,000 / 2^48). Where a saved scan has the name, the
new scan is saved under a fresh id, from the same root and start with new
random bytes, four ids at most, and stderr names the id it is saved under:
the output, printed before the save, gives the first. A save that finds
something other than a regular file at the name fails, and leaves it.

Where the filesystem has no such rename (NFS, 9p and some FUSE and overlay
setups on Linux; some volumes on macOS, an SMB share among them), the file
is given its name by a hard link, which never replaces either, and its
temporary name is then removed. A crash or a kill between the two leaves
the temporary name beside the saved scan, a second name of the same file:
`duscope scans --prune`, and the next save, remove it once its writer has
exited, at once where its process id names no process here, else after a
day ([Saves that share an index directory](#saves-that-share-an-index-directory)).
A filesystem with neither such a rename nor hard links refuses the save,
naming both errors; give `--index-dir` a directory on another filesystem.

### `scans --prune` after the clock is set back

A saved scan dated more than an hour after now is one no clock running
forward could have written: no verb takes it as `latest`, and
`duscope scans --prune` removes it, whatever the age of its root's other
scans. A clock that ran ahead and was then set back (a dual-boot machine
reading the hardware clock in the wrong zone until it syncs, a virtual
machine restored from a snapshot, a date set by hand and put right) makes
every scan saved while it ran more than an hour ahead such a scan: `--prune`
removes all of them, the newest scan of a root among them. No verb read them
before either: a verb reads the newest of the others, or scans again.

### Saving to an NFS directory without locks (Linux)

On Linux SQLite builds a saved scan's file under POSIX advisory locks
(`fcntl`), as its default VFS takes them, though nothing else opens the
file while it is built. On an NFS mount whose locks fail (an NFSv3 server
or client with no lock service running), every save fails with SQLite's
locking error. Mount the share with working locks, or give `--index-dir` a
local directory. On macOS the file is built without locks.

### A save stopped by a signal

From the creation of a save's temporary file to its rename, `SIGINT`,
`SIGTERM` and `SIGHUP` stop the save, which removes its file; then `SIGINT`
exits 130, and `SIGTERM` and `SIGHUP` end the process as their default
action does (a shell reports 143 and 129). The MCP server answers the call
whose save stopped `interrupted`, then ends the same way. `SIGKILL`, any
other signal, or a crash leaves the temporary file,
`scans/<id>.db.tmp-<pid>` in the index directory, and its lock file beside
it, the same name ending in `.lock`, and the system lets go of the save's
lock. Every save first removes such
files, as `duscope scans --prune` does, and the MCP server does so as it
starts ([Saves that share an index directory](#saves-that-share-an-index-directory)).

The rescan the interactive viewer runs aside (`r`) saves the same way, and
its save stops when the viewer ends: by `q` or `Ctrl-C` (keys in the
viewer, not signals), or by `SIGTERM` or `SIGHUP`. The viewer waits for the
save to remove its file, up to 2 seconds, before it gives the terminal
back; then `q` and `Ctrl-C` exit 0, and `SIGTERM` and `SIGHUP` end the
process as above. A stopped save ends in milliseconds: 24 stops at random
points of the save of a rescanned tree of 875,000 files (8 each of `q`,
`SIGTERM` and `SIGHUP`, a debug build on macOS) each ended the process
within 19 ms. Once the viewer is ending no save begins, and a rescan still
walking has nothing to remove, so the viewer does not wait for it. A save
still running when the wait is up ends with the process, which leaves its
files to the next save. The rescan stopped this way is not reported, and
its scan is not saved; one whose file has its name already stays. A
`SIGINT` sent from outside while the save runs stops it too, and removes
its file, but leaves the viewer running, which says the rescan was
interrupted ([`kill -INT` and `kill -QUIT` leave the terminal
raw](#kill--int-and-kill--quit-leave-the-terminal-raw)).

### Saves that share an index directory

Before it makes its temporary file, a save makes a lock file beside it,
named as the temporary file with `.lock` after, and takes an exclusive lock
(`flock`) on it; it removes the lock file only once the temporary file is
renamed or removed. SQLite never opens the lock file, so the lock covers
nothing SQLite reads or writes, on a local disk as on NFS or SMB. The
system lets go of the lock when the save's process ends, however it ends.
Every save, `duscope scans --prune`, and the MCP server as it starts keep a
write's files while that lock is held, whatever their age or the writer's
process id; a lock refused with `EACCES`, as a Linux SMB (CIFS) mount
refuses one another holds, counts as held. A writer in another PID
namespace, or on another system sharing the index directory, whose process
id names no process here, and one stopped for more than a day, keep their
files. Files whose lock is free go once their writer's process id names no
process here or they are more than a day old, the temporary file first and
then its lock file. A temporary
file with no lock file beside it, as an earlier duscope leaves one, and a
lock file with no temporary file, as a save killed as it began or ended
leaves one, are judged the same way. A sweep looks at a lock file under a
shared lock, which it holds until it has removed that write's files. The
save tries for its own lock 100 times, a millisecond apart, never waiting
for the lock itself. A lock file a sweep removed before its lock was had,
or whose lock a sweep's look still holds after those tries, the save makes
again, three times at most, and it makes its temporary file only once its
lock file is locked at its name. Where it does not get the lock, as on a
filesystem that takes no locks, it goes on, and its files are judged by the
writer's process id and their age alone.

Some locks hold only on the system that takes them: those of an NFS mount
with `nolock`, or with `local_lock=flock` or `local_lock=all`, of a CIFS
mount with `nobrl`, of a macOS mount with `locallocks`, and of a FUSE
filesystem without lock support. A save on another system sharing such
a directory does not see the lock, takes a writer whose process id names
no process there for gone, and removes its files, which fails that write
with `index_write_failed`. Mount
the share with locks every system sees, or give each system its own
`--index-dir`.

## Output

### Pages of a list

`top`, `stale` and `caches` on a saved scan page their rows: a `--json` answer
that `--limit` cut short carries `next_cursor`, and the same command with
`--cursor` and that text asks the next page. A cursor pages the query its first
page asked, on the scan it names: the verb, the path, the depth, the sort, the
size kind and the filters, and for `caches` the contents of the `[caches] extra`
table. A relative time (`--older-than 10d`, `--newer-than`, `stale`'s age) is
measured from the instant the first page was asked, and a bare `--since` or
`--until` date is the midnight it was in that page's zone, so the pages join
into the list the first page counted, with no row skipped or repeated, however
long after it each is asked. A cursor of another query, of another scan, one
edited, or one an earlier duscope wrote is refused with `invalid_cursor`: ask
the first page again, without `--cursor`.

An answer can be cut short with no cursor:

- `--limit 0` counts: it returns `total_count` and no row, and no cursor;
- only `--json` carries a cursor: the table and `--plain` do not, nor does a
  stream cut short by `--format ndjson --limit N`, whose last line says
  `returned_count` and `total_count`;
- `scan`, `rescan` and `import` list at most 25 rows and never page, saved or
  not: a saved scan's `next` names `top --scan ID`, which pages its rows;
- `top`, `stale` or `caches` with `--no-save`, where no saved scan held the
  path, have no saved scan to page;
- `tree`, `by-type`, `diff` and `caches --by-project` do not page.

Page a saved scan with `top`, `stale` or `caches` and `--cursor`, or ask for
every row with `--all`, or with `--format ndjson` and no `--limit`.

### A page deep in a list

On a saved scan, a page of `top --files` or `stale` by size reads the ids and
sizes of the rows before it from the index, and the entries of its own rows and
of the rows tied in size with its first, no more: a page deep in a long list
costs at most a few times what the first costs. On Linux (8 cores, a release
build), on a saved scan of 1,000,000 files in 1,000 directories of 1,000, with
every size distinct and with every size shared by ten files, a page of 100 rows
(`duscope top --files --scan ID --no-scan --json --limit 100 --cursor CURSOR`,
the cursor counting the rows before the page) took under 65 ms at every depth
measured, from 100 to 100,000 rows deep, and the first page under 33 ms (the
median of 5 runs). Another sort, `top` of directories, or a filter that reads
paths (`--glob`, `--exclude`) reads every row the filters keep, the same work
for every page.

A cursor that counts more rows before its page than the list holds, or none, is
refused with `invalid_cursor` once the rows are counted, without reading them:
in under 8 ms on that scan. For every row of a long list at once, `--format
ndjson` writes them as it reads them, in one pass.

### A stream cut short has no `end` line

With `--format ndjson` or `--plain`, the list verbs (`top`, `tree`, `by-type`,
`stale`, `caches`), `scan --reuse` and `diff` write each row as they read it
from the saved scan. A read that fails after rows were written (the file
damaged, or overwritten while it is read: `index_corrupt`, exit 5) ends the rows
there: those already written were read whole, and the row whose read failed is
not written, nor any after it. `ndjson` then has no `end` line: an `error`
line, the error envelope, follows on stdout in its place. Under `-o FILE` the
rows go to FILE and that `error` line to stdout: a regular file is written
whole or not at all, so it is left as it was, but a FIFO or a terminal has
had the rows as they came, and gets no `end` line and no `error` line. `--plain` has no trailer, so nothing on
stdout marks the cut: the output ends with the last row read, the error goes to
stderr, and the exit status is the only sign a script can test. The warnings
are lost too: `ndjson` carries them only in its `end` line, and `--plain` writes
them on stderr only after the last row. Act on streamed rows only once the `end`
line has come, or, for `--plain`, once the command has exited 0.

Under `--json`, and in a table, they hold their rows until the last is read,
so a failed read writes none of them: the error envelope alone under `--json`,
and nothing on stdout in a table.

`export` writes its rows as it reads them too, in every format, and holds that
it read every entry under the path: a read that fails, or that ends before the
last of them (a damaged page of the file that SQLite reads as the end of the
rows), ends the export with `index_corrupt`, exit 5, and no `exported` line on
stderr. Under `--format ndjson` the error is the last line on stdout, as JSON;
the other formats write it to stderr. So under `csv` and `qdirstat` stdout ends
at the last whole row, with nothing to mark the cut, as `--plain` does: the
exit status is the only sign. The JSON of `ncdu` and the XML of `gpscan` (in a
whole gzip stream) end part-way and do not parse. An `-o` file is written whole
or not at all.

The other verbs that read a directory's rows as one range of ids hold the same:
`by-type`, the count of `top --files` with a filter and of `stale`
(`total_count`), `clean`'s plan, and `rescan --incremental` where it keeps a
directory's rows from the saved scan; the MCP server's `duscope_by_type`,
`duscope_top`, `duscope_stale` and delete tools run the same reads. A read that
ends before the directory's last id fails with `index_corrupt`, exit 5, before
any row is written, and never answers from the rows before the damage. `clean`
and `rescan --incremental` hold each row as they read it. `by-type` and the
counts of `top --files` and `stale`, which only add rows up, hold four figures
of the ids a read gave instead: the number of rows, the least id, the greatest
and their sum must be those of each id of the directory once, so a read that
leaves an id out, or that a damaged page leads below the range or through a
page twice, fails as well. A file crafted so that its ids repeat in pairs that
balance, one above and one below each id they take the place of, passes those
figures: these verbs then count the wrong rows of the directory and exit 0,
though such a read never counts a row outside the directory, nor more rows
than the directory has ids. `by-type` of the root also counts the executable
files without an extension in a read of the whole of `files`, which no such
hold covers. The counts of `top --files` and `stale` are held where they are
read from the directory's range of ids; a size filter over a large directory,
counted along the index of sizes, and a depth filter, counted directory by
directory, are not. The counts `explain` and `summary` show of a
directory's read errors, excluded entries, volumes and dataless files come from
tables that hold rows for some ids only, so no such hold applies to them: a
damaged page there may leave rows out of those counts, with no warning.

### `scan.volumes` and a firmlink below the path (macOS)

A result read at a path names the volumes within it (`scan.volumes`): the one
the path lies on, found by the device of the directory read, and those
mounted at or under it. A volume reached through a firmlink below the path and
mounted elsewhere is not named: macOS's Data volume holds `/usr/local`, below
`/usr` on the System volume, so a read of `/usr` names the System volume
alone. Naming it would take a pass over every directory under the path, on
every list verb. `summary` gives each volume's share of the path's bytes there
(`result.volumes`), the Data volume's among them.

### `by-type`'s classes leave out directories' own bytes

`by-type` puts each file, symbolic link and other entry that is not a
directory in one class. A directory's own bytes, which hold its list of names,
are in none, and no class holds directories, so the classes add up to less
than the path's total by them. On ext4 a directory takes 4 KiB or more, so a
tree of 100,000 directories has at least 390 MiB in no class. On APFS a
directory takes no blocks, and the classes add up to the total, except with
`--size apparent`, where each directory's length counts in the total and in no
class.

### `top`'s filters judge the row cut-through lists

`top` lists a directory that holds a child directory of 80% or more of its
bytes as that child, up to three levels down (cut-through; the row's `via`
names the directories passed). The filters judge the row listed, never a
directory passed: the path, name, depth, size and times they read are the
child's. So a directory that matches them is left out when the one it is listed
as does not, and one that does not match is listed when its child does. With a
directory `big` of 100 MiB whose child `big/data` holds 85 MiB:

```
$ duscope top --min-size 90M                    # big is listed as big/data: left out
$ duscope top --min-size 90M --no-cut-through   # big, 100 MiB
```

`--no-cut-through` lists and judges each directory itself.

Only `--exclude` judges the directories above a row too: it leaves out a
directory with everything in it. With the same tree, `top --exclude big` lists
neither `big` nor `big/data`, while `top --exclude big/data` lists `big` as
itself, since cut-through never enters a directory `--exclude` leaves out.

## Deleting

### What is checked between the question and the move

On a terminal `clean` shows its plan and waits for `yes`, and the viewer's mark
pane does the same; the question waits as long as it takes to answer it. So
after `yes`, and before anything moves, the plan is made again: a `--from`
handle's fifteen minutes are checked, each item whose path still holds the
device and inode the plan saw is measured again, and what the items free now is
held to what the plan showed, within 1%, or to `--expect-bytes` when it was
given. An item that could not be read whole frees nobody knows what, so it is
held by itself, by its bytes on disk, those of it that could be read: what
arrives in a part that cannot be read goes unseen. The other items are held
together, so one that grew by what another lost goes unseen too. Past 1%
nothing moves (`expectation_mismatch`), and the message names the items whose
figures changed. An item gone or replaced since, or refused now, is not moved,
and the others go. `clean` says on a line of its own which item is refused now,
and why; the viewer's pane marks it as refused, and its totals leave it out.
`trashed_bytes` counts each item the Trash took at that last measure.

Two windows are left. What is written into a directory after it was measured
again, while the other items are measured and moved, goes with it: the window
is the time those walks and moves take, not the time the question waited.
`clean --yes` asks nothing, and acts on its plan as soon as it is made: there
the window is the plan's own walks. What closes both is the check made just
before each item goes, that its path still holds what the plan saw
(`path_changed` otherwise); it compares the entry, not what it holds. What
another program can still do after that check is
[below](#inside-a-folder-clean-checks-what-it-reads-not-the-plan).

Either plan is refused when what it reads of the saved scan is damaged
(`index_corrupt`): a row that does not fit the others or holds a value no scan
writes, a file's links where the tables do not agree on them, or an item without
a row, where its folder shows that one is missing or its handle was read from
that scan. No check can see damage that changed a file's name, or another value
in its row, into one that is possible.

### What a scan's excludes left out is no change

A scan leaves a file its excludes match (`--exclude`, `--exclude-from`,
`--ignore-from`, the configuration's `[excludes]`) out of its rows altogether.
So `clean`'s walk of a directory, which compares what it finds with the rows,
leaves out each file those rules match, matched as the scan matched them,
against the file's path below the scan's root, and counts its bytes on top of
the scan's figures: the directory is no change since the scan, and its figure
is an upper bound. A file of patterns that changed since the scan, or cannot be
read now, may not match what it matched then, so none of the files' patterns
are taken: what they left out reads as a change, and a `--from` handle to such
a directory fails `path_changed`. A file the rules match that arrived since the
scan is counted with those the scan left out; its directory reads as changed
by its own times.

### A btrfs subvolume is a mount point to `clean` (Linux)

A btrfs subvolume reports a device of its own, another than its parent
directory's, and `clean` tells a directory that is a mount point by its device
(a file, by whether it is a mount's root): a subvolume named as an item is
refused as `mount_point`, and `--permanent` stops at one under an item
(`refused_path`). There the hint names `btrfs subvolume delete`, which deletes
a subvolume, since `umount` does not apply to one that is not mounted on its
own; a subvolume that is also mounted on its own there is a mount point, and
its hint names `umount`.

### The Trash takes an item by its folder's id (macOS)

On macOS `clean`, the viewer and `duscope_delete` have the system move an item
to the Trash (`NSFileManager`), so that Finder can put it back. That call takes
a path, and a folder on it swapped for a symbolic link would lead the move to
another item. So duscope holds the item's folder open and names it to the
system by its id (`/.vol/<device>/<inode>`), never by its path.

A volume that cannot name a folder by its id therefore has no Trash for
duscope: the item stays where it is (`trash_unavailable`). FAT32, exFAT and UDF
cannot; APFS and HFS+ can (measured on macOS 27.2). Network volumes (SMB, NFS,
WebDAV) were not measured and probably cannot; one that does not say whether it
can is taken as one that cannot (`trash_unavailable`), and only a failure to ask
the volume fails the item with `io_error`. Either way the item stays. Move such an item to the
Trash in Finder instead, where its volume has one, or delete it for good with
`duscope clean --permanent`.

The system can find an item this way only where the item's path is at most 1,013
bytes long (1,023 before macOS 15.2, which adds a prefix, `/.nofollow`, that has
the lookup follow no symbolic link). An item with a longer path stays where it
is, and the message says that its path is too long for the Trash.

After the move duscope looks for the planned item where the system says it put
what it moved. When it is not there, what was moved stays in the Trash, and
`clean` fails for that item (`io_error`) with a message that says to look in the
Trash. duscope moves nothing back out of it: the way back runs through folders
it does not hold (`.Trashes` at a volume's root), and whoever may write the
volume's root could make that way lead to another of your files. Three moments
are left. The first two end in that failure, the third in a success:

- **The item's name, taken just before the move.** A program writing in the
  item's folder renames the item away and puts another entry under its name,
  in the instant between duscope's last look and the move. That entry goes to
  the Trash, and the item stays where the program put it; the entry can be
  moved back out of the Trash in Finder. This is the wider moment, and only a
  program that may already move or delete that entry can bring it about.
- **A folder on the way, replaced inside the move.** The system looks the
  folder's path up again within the one system call that moves the item, and a
  folder on that path that another program replaces in that instant leads the
  move into the other folder: with another folder on any release, with a
  symbolic link before macOS 15.2. The entry of the item's name there goes to
  the Trash. Tests made to cause it never did.
- **The item's name, taken just before the move, and the Trash replaced just
  after it.** A program that may write both the item's folder and the volume's
  root takes the item's name as above, and then puts a folder that holds the
  item in the place of `.Trashes`. duscope finds the item where the system says
  it put what it moved, so `clean` answers that the item was moved, while the
  entry that went to the Trash is the other one.

### Items iCloud keeps in sync stay where they are (macOS)

A folder iCloud keeps in sync has a Trash of its own: iCloud Drive's, and
Desktop's and Documents' when they are in iCloud. Named by its folder's id, an
item there is not seen as iCloud's: the system moves it out of the folder into
the account's Trash, and downloads it first where only iCloud holds its data
(measured on macOS 27.2). So `clean`, the viewer and `duscope_delete` leave such
an item where it is (`trash_unavailable`), as on a volume that cannot name a
folder by its id. Finder moves it to iCloud's Trash. `duscope clean --permanent`
deletes it for good, and iCloud deletes it on the account's other devices too.

duscope asks the system which Trash it would put the item in, a question that
makes and moves nothing. An item it gives a Trash other than the account's
(`.Trash` in the home the user database records for the account) or a volume's
(`.Trashes`) stays, and so does an item on the home's volume for which it names
no Trash at all, as it names none for a provider's folder itself (`~/Desktop`,
`~/Documents`, `~/Library/Mobile Documents`). What was measured, on macOS
27.2: the items of iCloud Drive, of Desktop and Documents in iCloud, and of the
apps' folders in iCloud Drive (`~/Library/Mobile Documents/<app>`) are given
iCloud's Trash, but for `.DS_Store` files, which iCloud does not sync, and
iCloud's own links; `~/Desktop`, `~/Documents` and `~/Library/Mobile Documents`
themselves are given none, iCloud Drive's folder and the apps' folders iCloud's
Trash, and every other item and folder read on the home's volume the account's
Trash. Another provider, such as one under `~/Library/CloudStorage`, was not
measured: it depends on the Trash the system names for its items. One it gives
that provider's own Trash stays as iCloud's do; one it gives the account's
Trash is moved there, out of the provider's folder.

Where the system names no Trash for an item, the item is still moved in two
cases: when it gives an error other than that there is none, or no path; and
when the item is on another volume than the home's, as on a disk image before
its first move to the Trash.

The system tells an iCloud item apart by the home the user database records
for the account, and in three states of that home it tells none apart. Each
state covers some volumes: every volume where the home cannot be found, the
link's and the folder's where the home is a symbolic link, and the home's own
where it holds no Trash folder. On those, an item the system gives a volume's
`.Trashes`, or such an error, is moved (on a linked home's two volumes, only
such an error), and every other item stays, with a message that names the
state; an item on another volume is moved or stays as with any other home
(measured on macOS 27.2; the last two with the home the process reads from the
user database changed, on disk images, and read only on the startup volume):

- **The home cannot be found:** no record of the account in the user
  database, a process that cannot reach that database, or a home folder that
  is gone. A process that cannot reach the user database (opendirectoryd) is
  given the account's Trash for every item, iCloud's too (measured, with a
  sandbox that denies that lookup).
- **The home is a symbolic link:** the entry the user database records is
  itself a link to the home's folder, as where a home moved to another volume
  is linked from where it was. The system then sees no iCloud folder: it names
  the account's Trash, through the link, for every item on the link's volume,
  iCloud's too, and the volume's `.Trashes`, or none, for every item on the
  volume the link leads to. Every item on either volume stays, whatever the
  system names for it; an item on another volume is moved as before. A link
  higher on the home's path changes nothing.
- **The home holds no Trash folder:** its `.Trash` is missing, or a file, or a
  link that leads to no folder. The system names no Trash for any item on the
  home's volume, iCloud's too, so every item there stays. Its own move to the
  Trash makes that folder (measured on a disk image), after which items are
  told apart again.

The question, with the home's lookup in the user database and up to three
`stat` calls, costs a median of 34 to 38 µs an item outside a provider's folder, and
135 to 213 µs an item inside one, where the system answers with the provider's
Trash: measured over runs of 1,000 and
10,000 questions about the existing entries of a folder, asked about in turn,
again and again (8 to 137 entries, in iCloud Drive, Desktop and Documents in
iCloud, `~/Library/Mobile Documents`, and two folders outside them), on an Apple
M5 Pro under load (load average 11 to 17, macOS 27.2). A `clean` of 10,000 items
takes about 0.45 s longer, under 2 s with a fourfold margin; 10,000 items inside
a provider's folder, which then stay, take about 2.1 s, under 9 s with that
margin.

A folder that holds a provider's folder is not one. `clean` of `~/Library`
moves iCloud Drive inside it (`~/Library/Mobile Documents`) to the account's
Trash, out of iCloud. The home folder, under a scan of `/` or `/Users`, is given
the account's Trash too (measured), but it holds that Trash, and the system
cannot move a folder into a folder inside it: `clean` of it fails, and nothing
moves (not run). `clean` refuses the home and what holds it (`home`), and the
index directory, what holds it and what is in it (`index_dir`). `~/Library` is
refused on the second count where duscope keeps its saved scans in the default
place, `~/Library/Caches/duscope`; where `--index-dir`, `DUSCOPE_INDEX_DIR` or
`XDG_CACHE_HOME` puts them elsewhere and no default index directory was made, it
is not. Nothing else is refused for what it means to the person.

### A home that `clean` cannot tell is in an item

`clean` refuses an item that is the home or an index directory, or that holds
one, or a link on the way to one, under any name its plan can read. The index
directories are the one the command uses, the default one, and the one that
holds the saved scan the plan is made from. `clean` cannot tell one that lies in
a folder you may not read, or that the item holds under another device number
(an overlay's layers, a disk image, a network mount of this machine): that one
goes with the item, and so does a saved scan whose file alone is a bind mount of
a file in the item, unless the plan is made from it. So on Linux, where a bind
mount gives a folder a second name, an item that holds the folder the home is
mounted from is refused for what the plan's walk of it meets, and a folder that
walk cannot read hides it. The home is the one `HOME` names: with `HOME` unset
or empty `clean` knows of none, and keeps none.

`clean` cannot follow a path longer than 4,096 bytes. Where the full path of the
home or of an index directory, its links followed, is longer, every plan fails
(`io_error`) and nothing moves, until the folder has a shorter path.

### The Trash on NFS, 9p and FUSE (Linux)

`clean` moves an item into the Trash with `renameat2` and `RENAME_NOREPLACE`,
so that the move never replaces an entry already there. Some filesystems
refuse that flag: NFS, 9p and Ceph, and a FUSE filesystem whose server does
not offer it (NTFS through ntfs-3g among them). There duscope first looks for
the name, and renames when nothing is there, as `mv -n` does. An entry another
program makes under that name in between is replaced: in the Trash, on the way
in, and at the item's own name when what was moved proves to be another entry
and is moved back. Only a program writing in that same directory at that
moment can bring this about.

### A volume's own Trash (Linux)

An item that is not on the home Trash's filesystem goes to its volume's own
Trash, as the XDG Trash specification says: `.Trash/<uid>` where the volume's
top folder holds a `.Trash` with the sticky bit that is not a symbolic link,
otherwise `.Trash-<uid>`, each made when missing. The top folder is the highest
folder on the way to the item that is on the item's device. duscope reaches it,
and the Trash below it, through the folders it opened on the way to the item,
one at a time and never through a symbolic link, so a folder on the item's path
swapped for a link while `clean` runs leads no part of the move elsewhere.

duscope uses a Trash folder there, and its `files` and `info`, only when it is
yours, you may read, write and search it, and no one else may write it: another
user who could write it could put entries of theirs in your Trash, or
`.trashinfo` files that send an item, when it is put back, where they say. The
specification asks none of this of `.Trash-<uid>`, so another program may have
made one that others may write (under a umask of 002, say). A `.Trash/<uid>`
that fails is passed over for `.Trash-<uid>`; a `.Trash-<uid>` that fails
leaves the item where it is (`trash_unavailable`), and the message says why.
Another user who makes your `.Trash-<uid>` first, on a volume you both may
write, keeps your items out of that volume's Trash.

Where neither `XDG_DATA_HOME` nor `HOME` names a home Trash, every item goes to
its volume's own. A value that is not an absolute path names none: the XDG Base
Directory specification has a relative `XDG_DATA_HOME` ignored.

### Inside a folder, `clean` checks what it reads, not the plan

`clean` holds each item to the plan: its device and inode are read again
through its folder, opened from `/` without following a link, just before the
item is moved or deleted. What is inside a folder item is not held to the plan.
`--permanent` checks each entry under it against what it has just read there,
never following a link and never crossing into a mount, as `rm -r` does: a
folder that a program which may write inside the item moves there after the
plan is deleted with it. A move to the Trash renames the folder whole, with
whatever it holds then.

`--permanent` removes an entry by its name, and the system removes whatever has
that name at that moment. So a program that may write in the folder that holds
the entry can put another in its place between the check of its device and inode
and the removal, and that one is deleted instead: a file or a link, or, where a
folder has just been emptied, an empty folder. The window is the time between
those two calls, for each entry. No folder that holds anything is removed this
way.

A folder with more than one hard link is refused when the plan is made
(`hard_linked_folder`), and `--permanent` reads each folder's link count again
just before it empties it: one that has been linked elsewhere since the plan
(HFS+, macOS) stays, with the folders above it in the item (`refused_path`). A
link made after that read, while the folder is being emptied, is not seen, and
the folder is emptied under that link too. Only one who may link that folder can
bring this about: its owner or root, or any user on a disk image attached
without owners; inside Time Machine's own backups, their access lists refuse
the deletion anyway. A volume that does not give a folder's link count is taken
to hold none with more than one.

The mount table is read again just before each folder is moved to the Trash,
and a folder with a volume mounted inside it stays where it is (`refused_path`).
A volume mounted inside the folder after that read and before the rename goes
to the Trash with it, still mounted there. Only one who may mount a volume on a
folder inside the item can bring this about, such as that folder's owner
through FUSE on Linux or `hdiutil attach -mountpoint` on macOS. Nothing of the
item is lost; unmount the volume before you empty the Trash.

That read finds the volumes mounted inside the folder by its path. A program
that may write in any folder on the item's path, however far above the item,
can rename the next folder on that path while the table is read, and a volume
mounted inside the item before the read is then missed: it goes to the Trash
with the item, still mounted there. The window is the time the read takes,
before each move, and again nothing of the item is lost.

## What `explain` reads of git

`explain`'s `git` facts are git's own answer, read from git's files, except
where this section says. They never run git.

### The repository is the nearest `.git`

The repository of a path is the nearest directory at or above it that holds an
entry named `.git`: a directory, or a file naming the git directory with a
`gitdir:` line. Nothing checks that the entry is a repository. git skips an
empty `.git` directory and looks further up, and refuses a `.git` file whose
git directory is gone; `explain` takes either as the repository, says nothing
there is tracked, and keeps its confidence. (Through the MCP server, a `.git`
file whose git directory is gone fails the lookup: see the MCP server's
section.)

### The configuration read, and what stays unread

Four keys are read, as git parses its configuration files (sections in any
case, quotes, escapes, comments, continued lines, and git's booleans: `yes`,
`on`, `1` and a bare key are true):

- `core.excludesFile`, `core.ignoreCase` and `core.precomposeUnicode`, from
  `$XDG_CONFIG_HOME/git/config` (else `~/.config/git/config`), `~/.gitconfig`
  and the repository's own `config` (a linked worktree's common directory's),
  the last value read winning, so the repository's wins, as in git. A relative
  `core.excludesFile` is read from the top of the working tree, as git reads it
  from wherever it runs; `~` and `~/` are the home.
- `extensions.objectFormat`, from the repository's `config` alone.

A value of these keys that git refuses (`ignoreCase = maybe`, a bare
`excludesFile`, an `objectFormat` other than `sha1` or `sha256`), or a file
read that git cannot parse, fails the lookup, as git exits with an error:
`git` is null and `confidence` low, and the evidence names the file and the
key, or the line git stops at (in a tool call, the file by its role and no
line), never the value. Where several are wrong, it names the one git names:
git parses the user's files first, then the repository's for its format (an
`objectFormat` it refuses or a line it cannot parse, whichever comes first),
and reads the values only then, the user's files first. A value git refuses
of a key `explain` does not read (`core.fileMode = maybe`) fails git and not
`explain`.

An exclude file that is a directory (`core.excludesFile`, its default
`$XDG_CONFIG_HOME/git/ignore`, or `info/exclude`) fails the lookup too, as git
cannot use it; a `.gitignore` that is a directory adds nothing, as in git. A
`core.excludesFile` under another user's home (`~name/`) fails the lookup
wherever it is set: git reads that user's file, or fails for a user that does
not exist, and `explain` looks up no user. So does `~` or `~/` without a home
(`HOME` unset), which git fails to expand.

Unread: `include` and `includeIf`, whose files are not read; the system file
(`/etc/gitconfig`); the configuration a linked worktree keeps for itself
(git's `worktreeConfig` extension); the `GIT_*` environment
variables (`GIT_DIR`, `GIT_CONFIG_GLOBAL`, `GIT_CEILING_DIRECTORIES` and the
rest) and `git -c`; a configuration file that is not UTF-8, which adds
nothing; and a `core.excludesFile` under git's prefix (`%(prefix)/`), which
names no file read.

### `$name` is a precious mark

A `.gitignore` line `$name` is read as gitoxide's mark of a precious file: the
path is `ignored` and `precious`. git has no such mark: it reads the line as a
pattern for a file named `$name`: under the pattern `$important.cache`,
`git check-ignore important.cache` exits 1.

### Below a sparse index's directory entry, nothing reads as tracked

A sparse index (`git sparse-checkout set --sparse-index`) keeps a directory
outside the sparse checkout as one entry that lists none of the files below it.
Below such an entry `tracked_inside` is false, `confidence` is at most
`medium`, and the evidence names the entry, as in `git: /repo/b is one entry of
a sparse index, which lists none of the files below it`. git reads the tree the
entry names, and says that a tracked file there is tracked. The entry itself,
and the directories above it, read as tracked.

### Names composed as macOS's git composes them, on every OS

Where `core.precomposeUnicode` is true, the names below the repository's root
are composed before they are compared with the ignore patterns and the index,
as git on macOS composes the names it reads from the disk; `git init` sets the
key on macOS. git on another OS ignores the key, so on Linux a repository that
sets it by hand reads composed in `explain` and byte for byte in git. The
composition is that of macOS's iconv, which git uses: a base character joined
to the combining marks after it, without decomposing first, so a singleton
such as U+212B ANGSTROM SIGN stays as it is, and without the composites Unicode
added after version 3.2, which macOS's table lacks (Balinese, and every
composite beyond the Basic Multilingual Plane). git 2.98 on macOS leaves
exactly those 24 of Unicode 13's 941 primary composites uncomposed, and
composes the other 917 as `explain` does. A name that is not UTF-8 is compared
as its bytes.

## The MCP server

### What a tool reads of the tree, it reads through descriptors

A tool call's path is resolved once, when the call is checked against
`--roots`, and what a tool then reads of the tree itself is read with no
symbolic link followed in any component (SECURITY.md, "Agent paths and
handles"). These differences from the command line follow from that.

- In `duscope_explain`, a file of a git directory that is a symbolic link
  (`.git/config`, `info/exclude`) reads as absent, where `duscope explain` in a
  shell follows it. A `.gitignore` that is a link reads as absent in both, as
  git has not followed one since 2.32. A `.git` or an index that is a link
  makes the git lookup fail, which the reply reports as low confidence: a
  repository whose `.git` is a link to its git directory has no git facts
  through the server.
- What a file names (a `.git` file's `gitdir:`, a worktree's `commondir`,
  `core.excludesFile`) is followed one name at a time, links included. What a
  repository's files within the roots name is read only within them, since a
  client that can write there may have set it: a server rooted at a submodule
  or a linked worktree whose git directory lies outside the roots has no git
  facts ("its git directory is outside the server's roots, or is not there"),
  and a repository's own `core.excludesFile` outside the roots is ignored,
  wherever its configuration lies. A `.git` or `commondir` outside the roots is
  followed as written, as from a shell, so a server rooted inside a submodule
  or a linked worktree has the same facts as a shell. The user's own
  configuration and the excludes file it names are read wherever they lie,
  except that one within the roots leads only within them: a `~/.gitconfig`
  under a root that links out of it, as a dotfile manager's may, is not read,
  and the default ignore file (`$XDG_CONFIG_HOME/git/ignore`) is then used
  where git would use the one it names. What such a configuration names must
  stay within the roots on the way, not only end there: under
  `--roots ~/proj ~/dotfiles`, with `~/.gitconfig` and `~/.config/git` links
  into the dotfiles, the ignore file the configuration names as
  `~/.config/git/ignore` is not read, since that way passes `~/.config`,
  outside the roots. A worktree whose git directory is gone fails the
  lookup, where a shell's still gives facts.
- Within the roots is within a root's directory, known by its device and
  inode, however a path spells it: macOS's `/System/Volumes/Data`, a bind
  mount at or above a root, or another case of its name. What duscope cannot
  know is a second name for a file within the roots: a hard link, a bind
  mount below a root, or a second mount of the same volume. A file the user
  names (`~/.gitconfig`, the ignore file) that is also one of those is read
  as the user's own, wherever a client may have written it; and a hard link
  a client makes within the roots to a file outside them, where the system
  lets it link a file it cannot read, is read as a file within them: as an
  ignore file it answers whole-line guesses (below), and never gives its
  text. A client that can write the user's git configuration can make git
  run its commands (`core.fsmonitor`, `core.hooksPath`) the next time the
  user runs git, which duscope never does.
- The ignore files of one lookup may hold 1 MiB within the roots and 1 MiB
  outside them, where a shell's lookup holds 1 MiB in all, so that what lies
  outside never decides whether a file a client wrote still fits.
- A failed git lookup names a `.git` or a `.gitignore` within the roots by its
  path, and any other file by what it is (`the index`, `the excludes file`),
  without the text where it stopped being text or the version an index gives.
  An ignore file holding a pattern past the caps on gitignore patterns fails
  it with one text, whichever line and cap, within the roots as outside them.
  A git directory a client may have named fails the lookup with one text,
  whatever stopped it. What is left: git's files outside the roots, read
  through a `.git` above them, and the user's own ignore file wherever it
  lies, still decide whether a path a client names under the roots is ignored
  or tracked, or that the file cannot be read or holds a pattern past those
  caps. A client that writes names
  under the roots can guess at the whole lines of such an ignore file: a call
  tests as many names as its path holds, so a line among N candidates takes
  about log2 N calls; no text of it comes back.
- Those rules hold for a client that writes nothing outside the roots. A
  client whose own writes reach further (its working directory holds a root,
  or it writes through a link the user made in a root to a directory outside)
  can write files duscope reads as outside. Through such a link it can write
  the user's own configuration or ignore file, if the user keeps them there,
  which then lead where it says. Above the roots it can write a `.git` naming
  any directory, so that a reply tells whether that directory is a git
  directory (facts) or not (the lookup fails), and a `.gitignore` that fills
  the 1 MiB allowed to what lies outside, so that a reply tells the size of
  the user's own ignore file.
- duscope's own configuration is found and read in a tool call as the user's
  git configuration is: followed one name at a time, and where it lies
  within the roots (under `--roots ~`, or a `--config` in a root) only within
  them, as a client may have written it; then read as a regular file of at
  most 1 MiB, opened without waiting. A default configuration that is not a
  regular file, or one within the roots that links out of them, is no
  configuration, where a shell reads it; a `--config` that is either fails
  every call. The files such a configuration names (`[classes] extra`, `[caches]
  extra`) must lead only within the roots too, or every call fails with
  `usage`, so a configuration kept in a served root that names a rules table
  outside the roots works from a shell, not through the server. The user's
  own configuration outside the roots names any file, and each is read as a
  regular file of at most 1 MiB. A configuration or `[classes] extra` table
  over 1 MiB works from a shell only, and a FIFO as the server's
  configuration, which a shell waits on, is no configuration to a tool call.
- A tool call compiles fewer globs than a shell, and each with less memory,
  so that what a client writes or sends bounds what one call holds
  ([SECURITY.md](../SECURITY.md#limits-on-memory-and-time) gives the
  figures). What a glob matches does not change.
  - A `[classes] extra` or `[caches] extra` table holds at most 1,024 path
    components or names and 64 KiB of glob text, the configuration's
    `[excludes]` at most 1,024 globs and 64 KiB, and a call's own `exclude`
    and `glob` arguments as many between them, counted before any is compiled;
    a tool's schema refuses an `exclude` or `glob` of more than 1,024 globs
    before the call runs. Past any of these the call fails with `usage`; a
    shell takes them.
  - A glob matched on its own compiles to at most 16 KiB of automaton, and a
    set of globs (the `[excludes]`, a call's `exclude` or its `glob`, a
    table's names) to at most 4 MiB, or the call fails with `usage`. From a
    shell either may take 10 MiB, past which the command fails with `usage`.
  - A call's scan runs at most 32 workers, whatever `[defaults] threads` or
    the platform's default would pick.
  - The lazy DFA that makes matching fast holds 32 KiB for a glob and 256 KiB
    for a set in a call; from a shell a set's grows with its globs. A set of
    more than about 500 short globs does not fit in a call's and is matched
    without it, far more slowly: 700 globs such as `word12` and `*.ext12` took
    about a minute over 200,000 paths on arm64 macOS and over two on Linux
    x86_64, where a shell took 6 to 13 ms. Costly globs take time as well, in
    proportion to the paths they are matched against: one run of 34,000 `*`
    took about 0.3 s for each KiB of path on arm64 macOS and 0.95 s on a busy
    Linux x86_64 host, so a call over 1,024 directories of 250-byte names ran
    to the 30 s it may run, and a call's scan with `[excludes]` at its cap
    took 39 s over 3,000 directories of 125-byte names on arm64 macOS and 57 s
    on that Linux host, within its 10 minutes. The same globs ending in `/`
    take as long over directories and twice as long over files, each file
    they match being matched a second time to tell which globs matched: on a
    busier Mac, 46 s over those 3,000 directories with the `/` as without it,
    and 95 s over 3,000 files of those names against 47 s without it; on a
    4-vCPU Linux x86_64 VM, 49 s over the directories either way, and 100 s
    over the files against 49 s. A directory's entries are matched one after
    another, so that about 18,000 such files in one directory take a call's
    scan to its 10-minute deadline on either system.
  - In a tool call the `exclude` and `glob` of `duscope_top`, `duscope_stale`
    and `duscope_by_type` match no path longer than 4,096 bytes, the most a
    call may name, though a call's own scan records longer ones: under `glob`
    such a row is left out, under `exclude` it is kept unless a directory above
    it within 4,096 bytes is excluded. Nothing warns of it. A call's scan
    matches `[excludes]` against every path, as a shell's does, and from a
    shell every path is matched.
  - A call past its deadline, cancelled, or whose client has gone matches no
    more of its globs or its configuration's, and builds no more paths, where
    before the next call waited for every path left: it waits for the one
    match in progress, of at most 4,096 bytes in `duscope_top`,
    `duscope_stale` and `duscope_by_type`, and in a scan, for each of the
    walk's workers, of the deepest path it has reached, which grows only as
    the square root of the time as it matches each directory on its way
    down. Workers that share a core each match on a share of it, so each
    reaches less depth but its one match takes longer, about as the square
    root of the workers per core (more where the cores are of two speeds, as
    on the Mac measured). A call's scan with `[excludes]` of 34,000 `*` down
    one chain, stopped at its 10-minute deadline, had reached 32 KiB of path
    over 255-byte names on arm64 macOS (54 KiB over 751-byte names, APFS's
    longest) and 24 KiB on Linux x86_64; one match of that path takes 10 s
    (16 s) on macOS and up to 21 s on Linux. With that glob, ending in `/` or
    not, and a chain of 255-byte names under every worker, the next call waits
    up to about 15 s (25 s over 751-byte names) at the default 16 workers on
    an 18-core arm64 Mac and 20 s (35 s) at a call's 32, and up to about 35 s
    at the default 12 workers on a 6-vCPU Linux x86_64 VM and 60 s at 32: the
    larger of the waits measured with that glob and with the costliest
    gitignore line an earlier duscope matched an `[excludes]` pattern ending in
    `/` by, whose one match took about as long. A glob ending in `/` matches a
    file it matches a second time, to tell which globs matched, as long again
    (for that path, 10.1 to 10.5 s against 9.9 to 10.5 s on macOS, 9.9 to
    10.0 s against 9.7 s on Linux), but a call stopped before that match
    skips it. A call over 200,000 paths, of 700 globs as above, ends within a
    second of its deadline.
  - A glob whose braces nest more than 80 deep fails with `usage`, from a
    shell as in a tool call: the regex parser nests at most 250 levels and a
    brace is up to three of them, so every glob within 80 compiles and the
    deepest shapes stop compiling at 82; one nested a few thousand deep
    overflowed the stack and aborted duscope.
- Each fact is of an entry under the roots, with one exception: the markers
  that make a directory a cache (`caches` in `duscope_explain`'s reply,
  `project_root` in `duscope_caches`') are looked for in every directory above
  the path up to `/`, as on the command line, but outside the roots only the
  vendored rules' markers: `package.json`, `Cargo.toml`, `pyproject.toml`,
  `setup.py`, `requirements.txt`, `build.gradle`, `build.gradle.kts`,
  `CMakeLists.txt`, `Podfile` and `composer.json`. So a reply about a path
  under a root can say whether one of those names is present in a directory
  above the roots, and which; nothing else of those directories comes back. Any
  other name, a marker of a `[caches] extra` table, is looked for only within
  the roots, whoever's configuration names the table: a client that writes
  there may have written it, and would choose the names. A project of your own
  whose marker is not a vendored one and lies above the roots is not found in a
  tool call; from a shell it is.
- A call opens each directory on its path once, the first time one of its reads
  needs it, and every later read of the call goes through that descriptor while
  the call keeps it (below). A directory moved or swapped for a link while the
  call runs is still read where the call first opened it, until the call lets
  it go; one that is gone reads as nothing there, so `duscope_explain` answers
  from the saved scan and `duscope_schema` with `scan_not_found`.
- A call keeps at most 4,096 directories open, and never more than a quarter
  of the process's soft descriptor limit, since a scan the call runs keeps up
  to half for its walk. When it keeps that many, it closes them all and keeps
  what it opens next, so a read below what it keeps opens the directories
  between again, still without following a link, and finds what stands at
  each of those names by then. A low limit costs the reads of one path time,
  not the answer: `duscope_explain`'s reads of a directory 2,008 levels down
  in a repository take 0.3 s under a limit of 4,096 descriptors, 1.6 s under
  256 and 6 s under 64, and a delete plan of three items 2,011 levels down in
  three branches 0.4 s under the default limit. A plan of many deep items
  pays it for each item, whose walk up opens the directories above it from
  `/` again each time it passes what the call keeps: 100 file items in one
  directory 2,011 levels down take 2.4 s under the default limit, 26 s under
  a hard limit of 1,024 and 95 s under 256, near and past the 30 s a call may
  run (`deadline_exceeded`), where a plan of 10 of them takes 2.6 s and
  9.6 s; 100 file items each at the bottom of its own branch 2,011 levels
  deep take 8.3 s, 36 s and 151 s, and a plan of 10 of them 3.2 s and 14 s
  (release builds on an Apple M5 Pro, other builds running). A call
  cancelled or past its deadline opens nothing more through descriptors:
  its remaining reads of the tree fail at once, git's files included. No read
  opens a directory whose path is longer than
  4,096 bytes, the most a tool call may name, so a file read lies at most one
  name past that. A path a file names (a `.git` file's `gitdir:`, a
  worktree's `commondir`, `core.excludesFile`) in such a directory is not
  read, and the git lookup fails, which the reply reports
  as low confidence.
- `duscope_explain` reads its facts one after another, and checks after the
  last that the entry is the one it read first, by device and inode. A tree
  that changes during the call can give facts from before and after the
  change, as two calls would. That second read goes through the directories
  the first opened, while the call keeps them (above), so it sees a change of
  the entry's own name, and of a directory above it renamed or swapped during
  the call only where the call let that directory go and opened its path
  again. The facts are still those of one entry, reached through the
  directories the call opened.
- `duscope_scan` and `duscope_delete`'s plan hold the directory they measure
  open once it is read, and walk that directory whatever its path leads to by
  then; the volumes a scan reports are those of the directories it holds. The
  plan's held directories, two descriptors each, count against the call's
  share above, and take at most half of it: past that the plan fails with
  `io_error`. A plan of 100 directories, the most a call names, fits under a
  soft limit of 1,600 descriptors or more, and the server raises its own to
  the hard limit, up to 65,536. A directory the plan may search but not list
  fails it with `permission_denied`, where the command line plans it without
  a figure.
  Where such a walk looks a mount up in the mount table by its path (on Linux
  before 5.8, whose `statx` gives no mount id, and on any kernel for a btrfs
  subvolume or ZFS dataset mounted below the root), it takes the path from the
  kernel's name for the directory it holds (`/proc/self/fd`) and the entry's
  name, never from the path it was given. On Linux before 5.8 a walk reads
  each directory's path from `/proc/self/fd` to find its mount, and a scan
  takes up to about 8% longer (measured on kernel 6.8 with the walk made to
  take that route).
- A walk opens the directories it reaches while it already holds 1,024
  descriptors open by their names below the nearest directory it holds, the
  bound directory at least, as every walk does
  ([SECURITY.md](../SECURITY.md#4-the-scanned-tree)): with no link followed
  in any component, and each read only when it is the directory its parent
  listed.

### What a refusal outside the roots still tells a client

A path outside the roots is refused with the path as sent and nothing else
(SECURITY.md, "The MCP server"), the same refusal whatever is there. The
server walks a path one part at a time and refuses it at the first part that
lies neither under a root, nor above one, nor on the way to one as it was
given, before it looks at anything below that part. What it looks at, and so
what can still differ, is the names directly in a directory above a root, or
on the way to one:

- A link of such a name is followed, so a client that names it learns, by the
  reply, whether it leads into a root, to a directory above one or on the way
  to one (the path is then read, or walked on) or not (refused). A file, a
  directory, a link that leads elsewhere and nothing at all get the same
  refusal, but for a directory on the way to a root as it was given: the walk
  goes on through it. So a client that has a link in a root lead through a
  guessed name and back learns which names are on that way, one at a time, and
  with them the spelling the root was given in.
- Looking at that name is one file system lookup and, where it is a link, a
  read of the link and the walk of its target, which looks at names of the
  same kind; that time is the only difference between such a refusal and
  another. One call tells little of a file or a directory (measured on macOS:
  the chance that one call for a name there took longer than one for a name
  not there was 0.50 to 0.58, over 1,500 calls each), but a client that times
  many calls may tell them apart. A link tells more, since its target is
  walked too: 0.78 for one to an absolute path outside, 0.90 for one whose
  target goes through `..` eight times, so a few calls may tell it from
  nothing. The walk looks no deeper than such names, so no path a client sends
  makes the difference grow.

One more differs by time, beside paths: `scan_id` takes a prefix of a saved
scan's id and opens each saved scan whose id starts with it before it hides
those the roots hide, so a client that times many calls may tell whether a
hidden scan's id starts with given digits. It learns nothing else of the scan.
A `cursor` takes only a whole id: any other is refused before a saved scan is
looked for.

And one reply that is not a refusal: `duscope_stale` with `atime` over a saved
scan taken above a root warns `atime_unreliable` of the volumes that scan
entered whose reads do not always move access times (each by its
`scan_volumes.atime_updates`), naming the one mount point where there is one. It judges every volume the scan entered, not
those within the path read, so the mount point it names may lie outside the
roots, where `scan.volumes` in the same reply leaves that volume out.

## The interactive viewer

### `kill -INT` and `kill -QUIT` leave the terminal raw

The viewer gives the terminal back (raw mode off, the main screen, mouse
reporting off) when it ends by `q` or `Ctrl-C`, an error, a panic, or the
signals `SIGTERM` and `SIGHUP`. In the viewer `Ctrl-C` and `Ctrl-\` are keys,
not signals; a `SIGINT` or `SIGQUIT` sent from outside it (`kill -INT`,
`kill -QUIT`) is not answered, and where it ends the viewer the terminal is
left as the viewer had it. `reset` gives it back. To end the viewer from
outside, send `SIGTERM`, `kill`'s default.
