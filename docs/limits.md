# Limits

What duscope cannot measure, or measures only within bounds, and why; with what
to do where something can be done. Some limits come from the operating systems
and hold for any disk-usage tool; the others are limits of duscope as it is
built. The warnings named here are explained in
[troubleshooting.md](troubleshooting.md). Where duscope differs from what a
`du` user expects (`-x` inside a macOS volume group, `--exclude-caches`
markers, patterns and case), see CAVEATS in `duscope man`.

## Shared blocks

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

Where duscope reads or removes through descriptors (`clean --permanent`,
`scans --prune`, and what an MCP tool call reads of the tree), it opens each
directory on the way from `/` without following a link. On Linux (`O_PATH`)
and on macOS 13 and later (`O_SEARCH`) that open needs only the permission to
search the directory, as a lookup by path does. macOS 11 and 12 have no such
open: their kernel takes `O_SEARCH`'s bit as no flag at all and opens the
directory to read it. So on those systems a directory on the way that may be
searched but not read (mode `0711`, another user's) stops each of them below
it: `clean --permanent` and `scans --prune` fail with `io_error` and remove
nothing, and a tool call reads nothing below it: the call fails, or leaves
the fact it would have read unread.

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

- `index_too_old`: the saved scan is older than `--max-age` (7 days by
  default), or, taken with `--attrs full`, was itself an incremental rescan.
- `volume_changed`: a volume's history is not the one the scan recorded
  (another device, another FSEvents database), or the scan recorded none.
- `fsevents_disabled`: logging is off on the volume (`.fseventsd/no_log`), or
  the volume is neither APFS nor HFS+. The history of a FAT or exFAT volume,
  whose coarse times need not change when a directory's entries do, and of a
  network volume, which holds none of the changes other machines make, is
  never used.
- `history_gone`: the history cannot stand in for the scan: the system is
  another build (an update of macOS makes the next rescan a full one), the
  event ids went back or wrapped, the volume was mounted again since, the
  history was not read to its end within 30 seconds under `--incremental`
  (each place the scan entered a volume has its own 30 seconds), the scan
  followed symbolic links, or the scan entered its root's volume at more than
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
  have run, together, twice the saved scan's own duration or 30 seconds,
  whichever is less. `--incremental` replays whatever it costs.
- `options_changed`: another version of duscope took the saved scan, or a file
  its options name (`--exclude-from`, `--ignore-from`, the configuration's
  cache rules) changed since.
- `post_check_failed`: the root, or a volume's mount point below it, is no
  longer the directory the scan read; or, before saving, it reads again 1% of
  the directories it took from the saved scan (at least 1,000, or all of them
  when there are fewer), and every file it took that shares its blocks or its
  inode, and one of them changed where the history reports no change.

FSEvents records a change to a file's contents when the file is closed, not as
it is written, so a file that grows while its writer holds it open (a virtual
machine's disk, a database, a log, a download) is in none of its reports. So an
incremental rescan also reads again, whatever the history reports, the
directory of each entry of a volatile set, which `scan.volatile_count` counts:

- the files a process of the scanning user holds open for writing below the
  root, which libproc lists with no privilege and without opening them;
- the saved scan's entries whose modification or status-change time lies
  within four hours before its start, or after it;
- the files the saved scan recorded as sparse.

What it cannot see: on the startup disk's Data volume, changes made from
recoveryOS or another system between a shutdown and the next startup (CAVEATS
in `duscope man`); and a file idle at the saved scan that another user's
process has opened for writing since and still holds open, which is in neither
the history nor the volatile set, and keeps its saved size until it is closed.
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
(`index_stale`), and so does a directory changed while the scan ran, whatever it
reads now. A file written in place under an unchanged directory does not.

The index directory and everything under it are left out, since every save
writes there; the scan's root never is. The first save into an index directory
that does not exist yet creates it, which changes its parent: where the scanned
tree holds that parent, that one scan checks stale.

## Size and memory

### The whole tree is held in memory

A scan holds every entry in memory until the walk is over and the index is
written: a 48-byte record per entry and another per directory, beside every
name and the smaller tables. Nothing streams entries into the index during the
walk, so a tree too large for the machine's memory cannot be scanned in one
piece. Scan its parts one at a time, or leave large subtrees out of the scan
with `duscope scan --exclude` or `-x`. (On the list verbs, `--exclude` leaves
rows out of the answer, not directories out of the scan.)

### At most 4 GiB of names

The names of a scan's entries are stored together, and their total cannot pass
4 GiB; nor can a scan hold more than about 4.3 billion entries. A larger tree
makes the scan fail with `io_error` ("the scan is too large for the arena: the
names fill 4 GiB") once its walk is over, and nothing is saved. With names of 20
bytes on average, the names fill 4 GiB at about 200 million entries.

### Fixed limits on input

Some inputs have a fixed limit, so that a client or a file cannot make duscope
hold or do without bound; they are listed in
[SECURITY.md](../SECURITY.md#limits-on-memory-and-time), and the MCP server's
in [mcp.md](mcp.md#limits). Among them: an MCP message of at most 1 MiB; at
most 64 requests, or 32 MiB of them, waiting behind the running call, past
which a request is answered `-31000` ("the server is busy"); a statement of
`query --sql` within its `--timeout` (5 seconds by default, 60 at most) and
256 MiB of SQLite's heap; and a compressed file `import` reads, 1 GiB once
decompressed. A scan has no such limit: nothing caps its depth, nor its
entries short of what the arena holds (above), and the time a chain of very
deep directories takes grows faster than its depth.

## Filesystems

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
does not know the mark never sets it.

Under `--follow-symlinks`, a symbolic link that leads to such a point mounts
it when the scan follows the link, whatever `-x` and `--include-network` say;
whether the scan then enters what was mounted follows the usual rules.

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
writes each row's path as its bytes. Some fields have no such twin and stay
lossy, among them `scan.root`, `scan.excluded[].path`, `query.path`, `via`,
`mount_point`, the commands in `next`, and the paths `scans` lists.

Over MCP such a path cannot be passed back: a tool takes a path as a JSON
string, which holds text only, and the one tool that takes a handle instead,
`duscope_delete`, takes it from `duscope_explain`, which takes a path. So no
tool can be asked about an entry whose path is not UTF-8. A tool can still be
asked about a directory above it whose path is.

## Output

### `--limit` does not apply to `--format ndjson`

Under `--format ndjson` the list verbs (`top`, `tree`, `by-type`, `stale`,
`caches`) and `diff` write every row, as `--all` does: `--limit` is not read,
so `--limit 2` writes all of them. Read only the lines needed, or leave out
`--format ndjson` for a page of `--limit` rows.

### A stream cut short has no `end` line

With `--format ndjson` or `--plain`, the list verbs (`top`, `tree`, `by-type`,
`stale`, `caches`), `scan --reuse` and `diff` write each row as they read it
from the saved scan. A read that fails after rows were written (the file
damaged, or overwritten while it is read: `index_corrupt`, exit 5) ends the rows
there: those already written were read whole, and the row whose read failed is
not written, nor any after it. `ndjson` then has no `end` line: the error
envelope follows on stdout in its place. `--plain` has no trailer, so nothing on
stdout marks the cut: the output ends with the last row read, the error goes to
stderr, and the exit status is the only sign a script can test. The warnings
are lost too: `ndjson` carries them only in its `end` line, and `--plain` writes
them on stderr only after the last row. Act on streamed rows only once the `end`
line has come, or, for `--plain`, once the command has exited 0.

Under `--json`, and in a table, they hold their rows until the last is read,
so a failed read writes none of them: the error envelope alone under `--json`,
and nothing on stdout in a table.

### `scan.volumes` and a firmlink below the path (macOS)

A result read at a path names the volumes within it (`scan.volumes`): the one
the path lies on, found by the device of the directory read, and those
mounted at or under it. A volume reached through a firmlink below the path and
mounted elsewhere is not named: macOS's Data volume holds `/usr/local`, below
`/usr` on the System volume, so a read of `/usr` names the System volume
alone. Naming it would take a pass over every directory under the path, on
every list verb. `summary` gives each volume's share of the path's bytes there
(`result.volumes`), the Data volume's among them.

## Deleting

### A btrfs subvolume is a mount point to `clean` (Linux)

A btrfs subvolume reports a device of its own, another than its parent
directory's, and `clean` tells a directory that is a mount point by its device
(a file, by whether it is a mount's root): a subvolume named as an item is
refused as `mount_point`, and `--permanent` stops at one under an item
(`refused_path`). There the hint names `btrfs subvolume delete`, which deletes
a subvolume, since `umount` does not apply to one that is not mounted on its
own; a subvolume that is also mounted on its own there is a mount point, and
its hint names `umount`.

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

## The MCP server

### What a tool reads of the tree, it reads through descriptors

A tool call's path is resolved once, when the call is checked against
`--roots`, and what a tool then reads of the tree itself is read with no
symbolic link followed in any component (SECURITY.md, "Agent paths and
handles"). These differences from the command line follow from that.

- In `duscope_explain`, a configuration or ignore file of the repository that
  is a symbolic link, at or below its root (`.git/config`, `info/exclude`, a
  `.gitignore`), reads as absent, where `duscope explain` in a shell follows
  it. A `.git` or an index that is a link makes the git lookup fail, which the
  reply reports as low confidence: a repository whose `.git` is a link to its
  git directory has no git facts through the server. The user's own
  configuration and the excludes file it names elsewhere are read as in a
  shell, and so is a git directory outside the repository that a `.git` file's
  `gitdir:` or a worktree's `commondir` names: by path, links followed. A `..`
  in the path either names, or in an absolute `core.excludesFile`, is resolved
  by name before it is read, where git resolves a symbolic link before it: a
  submodule's `gitdir: ../.git/modules/sub` names the superproject's
  `.git/modules/sub`, outside the submodule, read by path, and its files
  answer as in a shell, while a `..` that follows a link names the directory
  that holds the link, not the one git reads.
- Each fact is of an entry under the roots, with one exception: the cache
  markers that make a directory a cache (`caches` in the reply) are looked for
  in every directory above the path up to `/`, as on the command line, so a
  reply about a path under a root can say whether a marker's name is present in
  a directory above the roots. Nothing else of those directories comes back.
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
  its remaining reads of the tree fail at once, while git's files outside
  the repository, which it reads by path (above), are still read, each one
  file under its cap. No read opens a directory whose path is longer than
  4,096 bytes, the most a tool call may name, so a file read lies at most one
  name past that. A path a repository's files name (a `.git` file's `gitdir:`, a
  worktree's `commondir`, `core.excludesFile` within the repository) in such
  a directory is not read, and the git lookup fails, which the reply reports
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
  name, never from the path it was given.
- On macOS a walk opens by path the directories it reaches while it already
  holds 1,024 descriptors open. For a tool call those opens follow no link in
  any component (`O_NOFOLLOW_ANY`, macOS 11), and each is read only when its
  inode is the one its parent listed. On a system that does not refuse a link
  with that flag, such a scan reads none of those directories: each counts as
  unreadable.

## The interactive viewer

### `kill -INT` and `kill -QUIT` leave the terminal raw

The viewer gives the terminal back (raw mode off, the main screen, mouse
reporting off) when it ends by `q` or `Ctrl-C`, an error, a panic, or the
signals `SIGTERM` and `SIGHUP`. In the viewer `Ctrl-C` and `Ctrl-\` are keys,
not signals; a `SIGINT` or `SIGQUIT` sent from outside it (`kill -INT`,
`kill -QUIT`) is not answered, and where it ends the viewer the terminal is
left as the viewer had it. `reset` gives it back. To end the viewer from
outside, send `SIGTERM`, `kill`'s default.
