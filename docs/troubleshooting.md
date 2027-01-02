# Troubleshooting

What duscope's warnings and errors mean, why each happens, and what to do about
it. Every warning code and every error code has an entry under its own heading,
so `troubleshooting.md#partial_read` leads to `partial_read`. The limits behind
several of them are in [limits.md](limits.md).

## Reading a warning or an error

A warning does not stop a command: the result is printed, and the warning
follows it. On a terminal it is two lines on stderr, the message and a command
that helps, here after `duscope top`:

```text
warning: 3 directories could not be read; the totals are a lower bound
hint: Rerun duscope as a user who can read them, or with --strict to fail instead
```

In the JSON envelope (`--json`, and every answer to an MCP client) each warning
is an object in `warnings`: `code`, `message`, `count` (how many things it is
about, or null) and `hint` (or null). `-q` keeps warnings off stderr; the
envelope keeps them. A warning never changes the exit status, except
`partial_read` under `--strict`.

An error ends the command with a non-zero exit status. On a terminal it is the
message on stderr, then a `hint:` line:

```text
duscope: /srv/data does not exist
hint: Check the path, or run duscope scan without one
```

In JSON, stdout gets `"ok": false` and an `error` object: `code`, `message`,
`hint`, `retryable` (whether running the same command again may succeed) and
`fixable_by` (`user`, `agent` or `none`). On the command line
[`interrupted`](#interrupted) and [`index_stale`](#index_stale) write no error
envelope, and neither does [`index_write_failed`](#index_write_failed) after a
result was printed: their entries say what stdout holds then. The exit
statuses:

| Status | Meaning |
| --- | --- |
| 0 | success, partial reads included |
| 1 | a runtime error |
| 2 | a usage error |
| 3 | the path, or a saved scan asked for, does not exist |
| 4 | permission denied on a path or a file the command names, or a partial read under `--strict` |
| 5 | a saved scan is damaged, or written in an index version this duscope cannot read |
| 130 | interrupted (Ctrl-C) |

## Warnings

### `partial_read`

Directories under the path could not be read, or entries the directories it
read listed could not be examined, so the totals leave out what they hold: they
are a lower bound. `count` says how many, directories and entries together,
under the path read: a saved scan read at a path below its root counts those
within it. The message names each kind it counts. A directory is unreadable
when its permissions keep the user out, when macOS's privacy protections refuse
it (see [`full_disk_access_missing`](#full_disk_access_missing)), when it is
one of the macOS folders that refuse every process
([limits.md](limits.md#folders-no-process-may-read-macos)), or when reading it
fails otherwise (an I/O error, for one). Each such directory is in the rows with
the flag `unreadable` and the sizes of its own entry. An entry cannot be
examined when its directory can be listed but not searched (read permission
without execute, as mode 0644 gives a directory), or when reading it fails (a
loop of symbolic links under `--follow-symlinks`, a name too long, an I/O
error); it is in no row, and its directory's totals leave it out. Where
`~/Library/Mail` or `~/Library/Safari` is among the directories, the hint is
the one [`full_disk_access_missing`](#full_disk_access_missing) gives.

`clean` gives the same code for an item its plan could not read whole while it
measured it: what that item frees is unknown (`frees_bytes` is null), so no
`--expect-bytes` is met.

`scans` gives it for the files in the index directory's `scans` that its
listing, and its total, leave out: saved scans of an older index version,
which this duscope cannot read, in one warning, and in another the files
named as saved scans that cannot be read at all (a damaged file, one a newer
duscope saved, one the system refuses), with the first one's reason.
`count` says how many each. `scans --prune` gives the second for the files it
left alone.

What to do:

- `duscope explain --errors SCAN` lists the directories and entries a saved
  scan could not read, each with its error; `--debug` prints each one as the
  scan meets it.
- Scan again as a user who can read them, or, on macOS, grant the Full Disk
  Access the warning `full_disk_access_missing` asks for.
- To fail rather than answer with a lower bound, give `--strict` to a list verb
  (`top`, `tree`, `by-type`, `stale`, `caches`): it exits 4
  (`permission_denied`) when anything under the path could not be read, the
  directories and entries `partial_read` counts.
  Only those verbs take it, so only their hint offers it; `scan` and the other
  verbs take no `--strict`.
- For `clean`, make what is under the item readable, then run `duscope clean`
  again.
- For `scans`, `duscope scans --prune` removes the saved scans of an older
  index version; `duscope scans --check ID` says why another file cannot be
  read.

### `mounts_excluded`

The scan met mounted filesystems under the path and did not enter them, so what
they hold is not in the totals. `count` says how many, and `scan.volumes` names
each with its `reason`:

| `reason` | The volume | To enter it |
| --- | --- | --- |
| `network` | NFS, SMB, 9p, AFP, autofs, Ceph, virtiofs, WebDAV and the other network filesystems, and FUSE but on a disk (`fuseblk`, as ntfs-3g) | `--include-network` |
| `one_file_system` | any mount other than the root's, under `-x` | leave out `-x` |
| `kernel` | proc, sysfs, cgroup and the other kernel pseudo-filesystems, and macOS's devfs | never entered |
| `bind_cycle` | a bind mount of a directory already on the path, which would loop | never entered |
| `excluded_cache` | a mount point holding a `CACHEDIR.TAG`, under `--exclude-caches` | leave out `--exclude-caches` |

No volume carries the other values the schema allows for `reason`, which are a
directory's: `excluded` and `skipped_containers` mark a directory an exclude
pattern or `--skip-containers` kept the scan out of, a mount point among them,
which `scan.excluded` names instead; `firmlinked` marks, on macOS, the way into
the Data volume a scan does not take (its mount point, or its firmlinks), left
out so that nothing counts twice; `later_link` marks, on macOS, a later link of
a folder with more than one hard link (HFS+, as Time Machine makes), which the
scan lists without entering, its folder read through its first link
([limits.md](limits.md#a-folder-with-several-hard-links-hfs-macos)).

On Linux `count` also takes in each automount point the kernel had not mounted
yet, which the scan listed and did not enter, since entering it would have
mounted it ([limits.md](limits.md#automount-points-linux)). Such a point has no
row in `scan.volumes`; the message counts it apart, and its row carries the
flag `automount`. The same flags enter it: `--include-network`, without `-x`.

What to do: nothing, when the volume is not part of the question. Otherwise
scan again with the flag the table gives.

### `vanished`

Entries disappeared between the scan listing their directory and reading them:
something (a build, a package manager, a browser's cache) was changing the tree
while it was read. `count` says how many under the path read: a saved scan
records each directory's count, so a verb that reads part of it counts those
within it. A saved scan that keeps no such count, one saved by a build before
index format 3.0 kept it, gives the whole scan's. The scan block's
`vanished_count` is always the whole scan's. A directory that disappeared after
its parent listed it keeps its row, empty, and counts both among the
directories and among the vanished. So
does one that something else took the place of after the listing (another
directory, a symbolic link, a filesystem mounted on it after the listing),
which the scan does not read ([SECURITY.md](../SECURITY.md#4-the-scanned-tree)).
So does a directory that opening mounts where the scan does not enter what it
mounts: a name in any directory on an autofs mount without `--include-network`
or with `-x`, on Linux a ZFS snapshot under `-x`
([limits.md](limits.md#automount-points-linux),
[macOS](limits.md#automount-points-macos)).

What to do: scan again once the tree is quiet; for an automounted name, scan
with the flags that enter it, or leave it out (`--exclude`).

### `full_disk_access_missing`

macOS only. The privacy protections refused the scan two folders of the home,
`~/Library/Mail` and `~/Library/Safari`, so the folders they protect are left
out of the totals and counted as unreadable (`partial_read`). The grant belongs
to the app that runs duscope, not to duscope: the terminal app, or for
`duscope mcp` the app that runs the server. The message names that app when
duscope can tell it.

Full Disk Access has no API. Before a scan whose walk reaches your `~/Library`
(a scan of the home, of a directory above it such as `/`, or of `~/Library`, by
any of their paths), duscope tries to open both folders, and it warns when the
privacy protections refuse both. The warning comes with the scan that ran the
probe; a saved scan keeps the unreadable folders, not the warning, and a verb
that reads it later gives the same hint in its `partial_read`. What the probe
cannot tell is in
[limits.md](limits.md#full-disk-access-is-a-heuristic-macos).

What to do: open System Settings > Privacy & Security > Full Disk Access, turn
it on for the app the message names (add it with `+` if it is not listed), quit
and reopen that app if macOS asks, then run the command the hint names, whose
scan the next read of the path takes:

- `duscope rescan --full --scan ID PATH` where the scan was saved: the saved
  scan the verb read, the one a list verb saves before it answers, or the one
  `scan --save` or `rescan` saved. The rescan takes that scan again, with its
  options, into its index directory; the hint adds `--index-dir DIR` where the
  scan is in another index directory than a command without the flag reads. A
  rescan that reads only what changed would keep the two folders unread, since
  the grant changes nothing on disk.
- `duscope scan --save PATH` where nothing was saved: under `--no-save`, where
  the index directory refused the save
  ([`index_not_saved`](#index_not_saved)), or for a tree `import` read, which
  no rescan takes again. A later read takes the new scan over any older saved
  scan of the path.

For an MCP client, restart the client, then call `duscope_scan` again, which
saves its scan.

### `dataless_present`

macOS only. Files under the path are cloud placeholders (iCloud Drive,
Dropbox, OneDrive) whose content is not on this disk: they count at their
logical size in apparent sizes, they take no space here, and deleting them
frees nothing on this disk. `count` says how many. duscope reads their metadata
only and never downloads them.

What to do: nothing; totals of bytes on disk leave them out already.
`duscope summary PATH` gives their logical size as `dataless_bytes`.

### `upper_bound`

Some files under the path may share blocks with other files, so the totals may
count those blocks more than once: they are an upper bound. On APFS this is a
clone written to since it was cloned, which still shares some of its blocks;
APFS says only that it may share blocks, so duscope counts it in full and marks
every directory above it. Those rows carry the flag `upper_bound`, and
`explain` says `freeable_kind: upper_bound`. The warning has no hint: nothing
needs fixing, but a deletion there frees less than the figure may suggest.
[limits.md](limits.md#apfs-clones-written-to-since-they-were-cloned) has the
details, and why Linux reflinks raise nothing.

### `clones_unavailable`

`--clones` was given, and the scan read a filesystem that reports no clone ids:
every filesystem on Linux, and on macOS any volume but APFS. There clones count
in full, as `du` counts them. APFS clones are counted once without the flag,
which is the default.

What to do: leave out `--clones` where it cannot apply. On Linux,
`duscope explain --clones PATH` sizes the extents the files under a path share
(btrfs and XFS reflinks).

### `stale_index`

The answer comes from a saved scan that finished longer ago than `--max-age`
(7 days unless the flag, or `max_age` under `[defaults]` in `config.toml`, says
otherwise): it is the tree as it was then. Every verb that reads a saved scan in
place of scanning can give it: the list verbs, `summary`, `explain`, `clean`,
`query`, `export`, `render` and `view`. They read the newest saved scan that
holds the path, however old: `--max-age` decides only the warning. A verb that
would scan in its place (all but `explain` and `clean`, which read the newest
whatever its options) takes only a scan taken with the options it would scan
with, the files of patterns they name unchanged since (`--threads` and `--size`
do not count, and a scan taken with `--attrs full` answers a verb without it).
So a scan saved by `scan --exclude` answers those verbs only where `--scan`
gives its id or its file, or where `[excludes]` in `config.toml` holds the same
patterns: on the list verbs, `--exclude` leaves rows out of the answer, not
directories out of the scan.

`max_age` under `[defaults]` is `rescan`'s `--max-age` too: a saved scan whose
tree was last read whole longer ago than that makes an incremental rescan read
the tree whole (`fallback_reason` `index_too_old`,
[limits.md](limits.md#fsevents-history-is-advisory-macos-rescans)).

What to do: `duscope rescan PATH` measures the tree again with the saved scan's
options (on macOS reading only what changed, where it can), or
`duscope scan --save PATH` takes a new scan; verbs then read the new one. To
accept an older scan, give a longer `--max-age`.

### `scan_age`

`stale` answered from a saved scan older than a tenth of the window it asks
about (`--older-than`, 180 days by default, so 18 days). It judges files by the
times the scan read: a file modified or removed since is still listed as the
scan saw it.

What to do: `stale` run again alone reads the same saved scan, so measure the
tree again first with the command in the hint, `duscope rescan` of that scan,
or for an import, which cannot be rescanned, `duscope scan --save` of its root;
then run `duscope stale` again.

### `atime_unreliable`

`stale --atime`, or `top` or `tree` under `--time atime` with a bound, judged
files by when they were last read, and on a volume the scan entered a read does
not always move a file's access time, so a file read recently can look
untouched. Each volume says how reads move its access times
([`scan_volumes.atime_updates`](index-format.md#scan_volumes)), and the warning
follows it:

- mounted `noatime`, or read-only: no read moves them;
- mounted `relatime` (Linux): a read moves them at most once a day, which
  matters only for an age under two days, so the warning comes only then;
- macOS without `strictatime`: only the first read after a change moves them.
  `stale --atime` keeps a file there only when no read followed its last
  change (its access time is earlier than its modification time), and the
  message names that rule; a file read since its change is left out, however
  long ago the read was. A read never moves an access time equal to the
  modification time, so a file whose two times are equal (after `touch`, or
  unzipped from an archive that stores one time) is left out too, read or not;
- `strictatime`, and on Linux a mount with no access-time option: every read
  moves them, and no warning comes.

A scan saved before the volumes recorded this warns where a volume is mounted
`noatime`, `relatime` or `lazytime`. `count` says how many volumes the warning
is about.

What to do: `duscope stale` without `--atime`, which judges files by their
modification and change times; for `top` and `tree`, `--time mtime`. To have
every read counted, mount the volume `strictatime`.

### `tz_unavailable`

`--since` or `--until` was given a date as `YYYY-MM-DD`, which means midnight in
the local time zone, and that zone could not be read, so the date was read as
midnight UTC. The message says which of two causes it was:

- `TZ="Europe/Pariss" names no zone the system can read`: the `TZ` variable is
  set, and it names the zone, so the system's own is never asked. Its value is
  no zone the system's zoneinfo holds and no zoneinfo file either: the name has
  a typo, or the system has no zoneinfo, or not that zone's (a minimal
  container). What to do: check the name against the zones the system holds
  (`ls /usr/share/zoneinfo`). If that directory is missing or lacks the zone,
  install the time-zone database (the `tzdata` package on Debian and Ubuntu).
  Or unset `TZ` for the system's own zone; an empty `TZ` is UTC.
- `the system has no zoneinfo for the local zone`: `TZ` is not set, and the
  system's zone has no zoneinfo (a minimal container). What to do: install the
  time-zone database (the `tzdata` package on Debian and Ubuntu).

Either way, a date in RFC 3339 with its offset (`2026-01-01T00:00:00+02:00`)
needs no zone.

### `excluded_truncated`

An envelope names in `scan.excluded` at most the first 20 directories, in the
scan's order, that the excludes (`scan --exclude`, `--exclude-from`,
`--ignore-from`, `--exclude-caches`, `--skip-containers`, the configuration's
`[excludes]`) kept the scan out of under the path: every verb's but those of
`summary`, `schema` and `explain` of a path, which name every one. `count` says
how many more there are. `scan.excluded_count` is another figure: the
directories not entered and the files left out by the excludes, in the whole
scan; after an incremental rescan that read only part of the tree, its files
are those the saved scan left out.

What to do: the command in the hint (`duscope summary --scan ID PATH --json`)
lists every one under the path.

### `compared_in_part`

`diff` compared two scans that do not hold the same entries, and counted apart
what only one of them holds rather than list it as changes. A directory one
scan read and the other did not is no row, and nothing below it is compared:
one an exclude pattern, a cache rule (`--exclude-caches`) or
`--skip-containers` kept a scan out of, the mount point of a filesystem it did
not enter (`-x`, a network or a kernel filesystem), an automount point it did
not mount, or a directory it could not read. Against an import, so is what the
import's file cannot hold: a `.gpscan` leaves out entries of no bytes and the
later links of a hard-linked file, and gives a folder no bytes of its own, so
those, and the bytes each directory of the other scan takes itself, are
counted apart; a name it wrote with a space or a `?` for what XML cannot hold
is the same entry, and an entry of a kind the file cannot hold (in a `.gpscan`,
or in an ncdu or gdu file without its mode) is compared by its size. The
message names each cause, the scan it was in and how many entries, then the
bytes counted apart in each scan. `count` is the entries counted apart, each
directory once however much it holds.

`added_bytes`, `removed_bytes` and `net_bytes` leave out what is counted apart,
so `net_bytes` is then no longer the new total less the old: it is the change
in what both scans hold, each total less what is counted apart in it. One case
is not exact: when the link that holds a hard-linked file's bytes is in a
directory only one scan read, the other scan charges the bytes to another link,
outside that directory, so `net_bytes` moves by the file's bytes with no row.

What to do: compare two scans saved with the same options and by the same user
(`duscope scan --save`), and a scan with a scan rather than an import. The
scans' `scan.excluded` and `duscope explain --errors SCAN` name the directories
each scan did not read.

### `spilled`

The JSON envelope was longer than `--max-chars` (24,000 characters by default,
about what an agent's tool reads inline), so it went to a file under the index
directory's `out/`, mode 0600, and stdout got a short envelope instead:
`spilled` names the file with its rows and bytes, and `preview` holds as many
of the first five rows as fit in `--max-chars`. When the first row alone does
not fit, its longest values are cut short, or the row is left out, and
`preview_truncated` is `true`. `count` is the number of rows. `scans --prune`
removes such files after seven days. Through the MCP server the envelope
spills past `--max-chars` less 1,000, the whole short envelope fits in that,
and the server keeps only the newest 16 of its tools' files, within 64 MiB
([mcp.md](mcp.md#limits)).

What to do: read the file; or ask for less (`--fields`, a smaller `--limit`);
or write the whole envelope where you choose with `-o FILE`, which no limit
applies to. `--max-chars 0` turns the limit off.

### `changed_since_scan`

`clean` found items that differ from the saved scan's rows (their size, times or
links, or for a directory what it holds), so its plan measured them from the
tree as it is now. `count` says how many. A directory measured that way is an
upper bound in the plan. An item given as a `--from` handle that has changed
fails instead ([`path_changed`](#path_changed)).

What to do: review the plan. The hint's command (`duscope rescan`) measures the
tree again, so that the next plan starts from it.

### `working_dir_in_plan`

The plan of a `clean` acts on the directory the command runs in, or on one that
holds it, and the message names that item. The run goes on, and its exit status
is what it would have been: with `--yes`, or `yes` at the prompt, the directory
goes, and the shell that ran the command is left in one that is in the Trash, or
gone, where most commands then fail. A plan that refuses the item does not warn.
Under `duscope mcp` the working directory is the server's.

What to do: `cd` to a directory outside the item first, and name the item by its
path from there. For a server, start it in a directory outside the item.

### `index_untouched`

`clean` moved items to the Trash or deleted them, or the interactive viewer
moved them to the Trash, and the saved scans still hold them: a saved scan is
never changed. Until the tree is measured again, answers from those scans still
count what went.

What to do: the command in the hint, `duscope rescan` (for a tree read by
`import`, which cannot be rescanned, `duscope scan --save` of its root).

### `index_not_saved`

A verb that saves the scan it runs as well as answering (`top`, `tree`,
`by-type`, `stale`, `caches`, `summary`, `render`, `view`, `export` and
`query`, when no saved scan holds the path) could not save it, and answered from
the scan all the same: exit 0, and `scan.id` is `null`. Such a verb saves before
it prints, and gives this warning, after the scan's own, where the index
directory had no room or no leave for the save: the volume is full (`ENOSPC`), the quota is spent
(`EDQUOT`), the volume is read-only (`EROFS`), or the directory may not be
written (`EACCES`, `EPERM`); and where there is no index directory ("no index
directory: neither HOME nor XDG_CACHE_HOME names an absolute directory"). The
message names the directory and the cause. `view` shows it in its frame and
again on stderr when it ends; `render` and `export` write it on stderr.
`--no-save` asks for no save, and gets no warning.

A quota spent while SQLite writes the file's pages reads `disk I/O error`, with
no cause duscope can tell, so it is [`index_write_failed`](#index_write_failed);
so is any other failed save, before anything is printed. A save asked for
(`scan --save`, `scan -i --save`, `rescan`, `import`, and under `duscope mcp`
`duscope_scan`) fails `index_write_failed` for every cause.

What to do: the hint's command: give `--index-dir` (or `DUSCOPE_INDEX_DIR`) a
directory you may write that has room, or add `--no-save` when the scan need
not be kept.

### `attrs_not_collected`

As an error, exit 1: the command needs an attribute that only a scan with
`--attrs full` collects (the access or birth time, mode, owner or group), and
the scan it read has the basic attributes: `--time atime` or `btime` with a time
filter, `stale --fields` naming `atime`, `stale --atime`, or `export --format
qdirstat`. The last two imply `--attrs full`, so they fail only on a scan named
with `--scan`, and `export` with `--attrs basic`.

What to do: run the command again with `--attrs full`. A verb given it reads
only saved scans that have the full attributes, and scans when there is none. A
scan named with `--scan`, or by a `--cursor`, is read whatever its attributes:
give `--attrs full` in its place, or name a scan taken with `--attrs full`. Over
MCP, call `duscope_scan` with `attrs` `full`, then the tool again with that
scan's id as `scan_id`.

On a saved import, as an error, exit 1: the command needs what the import's
file did not hold. Every age question (`stale`, `--older-than`,
`--newer-than`, `--since`, `--until`, `--sort mtime`) needs modification
times, which ncdu writes only under `-e`; `--time ctime` with a time filter
needs change times, which no import holds; `export --format qdirstat` needs
owners and modes, which ncdu writes only under `-e`. What to do: export the
tree again with `ncdu -e -o FILE` and import that file, or scan the tree with
`duscope scan --save`.

As a warning, on `stale` over a saved import: the import holds no change
times, so `stale` judged the modification times alone. What to do: scan the
tree with `duscope scan --save` to judge its change times too.

### `deprecated_flag`

Reserved for a flag that is deprecated: such a flag keeps working for one minor
release, with this warning naming what replaces it, before it is removed. No
flag of this release is deprecated, so no command gives it.

## Errors

Each code carries its exit status and, unless the occurrence says otherwise,
these values of `retryable` and `fixable_by`; an occurrence may differ where its
situation does, and the code's entry says where.

| Code | Exit | `retryable` | `fixable_by` |
| --- | --- | --- | --- |
| [`usage`](#usage) | 2 | false | agent |
| [`scan_not_found`](#scan_not_found) | 3 | false | agent |
| [`invalid_cursor`](#invalid_cursor) | 2 | false | agent |
| [`unknown_field`](#unknown_field) | 2 | false | agent |
| [`attrs_not_collected`](#attrs_not_collected) | 1 | false | agent |
| [`incompatible_scans`](#incompatible_scans) | 2 | false | agent |
| [`confirmation_required`](#confirmation_required) | 1 | false | user |
| [`expectation_mismatch`](#expectation_mismatch) | 1 | false | user |
| [`refused_path`](#refused_path) | 1 | false | agent |
| [`handle_invalid`](#handle_invalid) | 1 | false | agent |
| [`handle_expired`](#handle_expired) | 1 | false | agent |
| [`trash_unavailable`](#trash_unavailable) | 1 | false | user |
| [`path_changed`](#path_changed) | 1 | true | agent |
| [`untrusted_index`](#untrusted_index) | 1 | false | user |
| [`not_compiled`](#not_compiled) | 2 | false | user |
| [`not_available`](#not_available) | 2 | false | none |
| [`deadline_exceeded`](#deadline_exceeded) | 1 | true | agent |
| [`index_version_mismatch`](#index_version_mismatch) | 5 | false | user |
| [`index_corrupt`](#index_corrupt) | 5 | false | user |
| [`index_write_failed`](#index_write_failed) | 1 | true | user |
| [`index_stale`](#index_stale) | 1 | false | agent |
| [`sql_denied`](#sql_denied) | 1 | false | agent |
| [`sql_timeout`](#sql_timeout) | 1 | true | user |
| [`io_error`](#io_error) | 1 | true | user |
| [`permission_denied`](#permission_denied) | 4 | false | user |
| [`interrupted`](#interrupted) | 130 | true | agent |

### `usage`

Exit 2. The command line is wrong: an unknown flag or verb, a missing or bad
value (`m` in a duration, which could be minutes or months), flags that
conflict (`--limit` beside `--all`, for one), or a `--limit` above 100
without `-o FILE` or `--format ndjson`. The message says which: a required
argument not given is named (`<NEW>`, `--sql`), and a value that names no saved
scan, or an id prefix that more than one saved scan's id starts with, is named
by the argument it was given to (`--scan`, `--errors`, `--check`, `<OLD>`,
`<NEW>`).

An age (`--older-than`, `--newer-than`, `--max-age`, `--reuse`) is a whole
number of `h`, `d`, `w` or `y`: the smallest unit is an hour, `m` is refused,
and so is a fraction (`0.5h`). A date (`--since`, `--until`) takes two forms and
no other: `YYYY-MM-DD` alone, midnight in the local zone, or an RFC 3339
timestamp with its offset (`2026-12-23T09:00:00Z`,
`2026-12-23T09:00:00+01:00`) and at most nine fraction digits. A time of day
without an offset (`2026-12-23T09:00`) is refused, never read as its day's
midnight, and the hint shows both forms. A date later than
`9999-12-30T22:00:00Z`, the last instant duscope reads, is refused too.

A file a flag names (`--exclude-from`, `--ignore-from`, `--classes`), the
configuration file `--config` names, or a table the configuration names
(`[classes] extra`, `[caches] extra`) gives it too where duscope cannot use
it: it does not exist, its name is too long, a loop of symbolic links stands
in its place or on the way to it, it is a directory, or its text is not what
the flag reads. A file `--exclude-from`, `--ignore-from` or `[caches] extra`
names gives it as well where it is a FIFO or too large, and so, under
`duscope mcp`, do the configuration file and each table it names. A socket, or
a device that cannot be read, gives it from every flag, from `--config` and
from each table the configuration names, on the command line and under
`duscope mcp` alike. The hint names the flag, or the configuration. One this
user cannot read is [`permission_denied`](#permission_denied); `import`'s file
is [`io_error`](#io_error), and an index file `--scan` names
[`scan_not_found`](#scan_not_found).

Under `duscope mcp`, a configuration file within the roots, which a client
may have written, must name tables that can be followed within them
([limits.md](limits.md#what-a-tool-reads-of-the-tree-it-reads-through-descriptors)):
one that cannot, whatever the reason (it leads out of the roots, or a
directory on the way is closed to this user), fails every call with `usage`,
"duscope's configuration file cannot be used", where a shell answers for the
reason. A table the server's own configuration names, outside the roots,
answers with the code a shell gives, its message naming the table's role.

An error in the configuration file, in a `[defaults]` key, an `[excludes]`
pattern or a table it names, names the file and the line of the value, and is
reported as the flags and the environment ask, never as the file's own
`format` asks.

`rescan` reads again the `[caches] extra` table its saved scan was taken with,
which the configuration in force may not name. Where that table is gone, or is
no longer one duscope can use, the message names "the saved scan's
`[caches] extra`", and the hint says to put the file back or to save a scan
with today's configuration (`duscope scan --save`); it is reported as the
flags and the configuration in force ask.

`duscope view` and `duscope scan -i` give it too, before any scan, when the
viewer cannot start: stdout is not a terminal (a pipe, a file, `-o`); the
output is one for programs (`--json`, `--plain`, `--format` or
`DUSCOPE_FORMAT` naming `json`, `plain` or `ndjson`, `CI`, or an agent's
environment, where `CLAUDECODE`, `CODEX_THREAD_ID`, `CODEX_VERSION` or
`GEMINI_CLI` is set); or the terminal is smaller than 80×24.

Under `duscope mcp`, `duscope_delete` gives it too for an item whose `path` is
not the path its handle names, byte for byte (`items[N].path` says which): send
each path as `duscope_explain` gave it with the handle, its `query.path`.

`query --sql` gives it for a statement SQLite cannot compile (a misspelt table
or column, a syntax error), and for one that names a parameter other than
`:root_id` and `:root_last`, such as `$root_id`, `?1` or `?`, which would read
NULL, or another's value (`?1` after `:root_id`); where SQLite numbers the
parameters past ten (eleven names, or `?10` and one more), the message gives
SQLite's words, "too many SQL variables".

A command that needs an index directory gives it when there is none, before it
walks or reads anything: "no index directory: neither HOME nor XDG_CACHE_HOME
names an absolute directory". Each command resolves the directory once, before
its verb runs, as [index-format.md](index-format.md) says; there is none when
`--index-dir`, `DUSCOPE_INDEX_DIR` and the configuration name none, and
neither `XDG_CACHE_HOME` nor `HOME` is an absolute path.

- These need one: `scans`; `mcp`, which then does not start; `rescan`;
  `diff` where either side is `latest` or an id prefix; `clean`, for its
  `--from` handles, whose key is in the index directory, and for its plan,
  unless `--scan` names an index file `--trust` names; `explain --errors` with
  `latest` or an id prefix; on any verb, `--scan` with an id prefix or with
  `latest` (`view latest` too), and `--no-scan` without `--scan`; and the saves
  asked for, `scan --save`, `scan -i --save` and `import`.
- These need none: `scan` without `--save`; `explain PATH`, which answers from
  the path itself, with no handle; `schema` without `--scan`; an index file
  `--scan` or `--errors` names that `--trust` names, and `diff` of two such
  files; `agent`, `man` and `completions`.
- A verb that saves the scan it runs as well as answering (`top`, `tree`,
  `by-type`, `stale`, `caches`, `summary`, `render`, `view`, `export`,
  `query`) answers, saves nothing, and says so with
  [`index_not_saved`](#index_not_saved). `--scan latest`, and `view latest`,
  named, are refused all the same: `latest` names a saved scan, which only an
  index directory holds, where the same command without it scans.

An empty `index_dir` in the configuration file names no directory, and is
refused at its line ("[defaults] index_dir is empty, which names no
directory"): remove the key, or give it a directory. An empty
`DUSCOPE_INDEX_DIR` is unset.

What to do: correct the command; `duscope VERB --help` lists the verb's flags.
For the viewer, run it in a terminal of at least 80×24, or use `duscope top`
or `duscope tree` for text. With no index directory, give `--index-dir` (or
`DUSCOPE_INDEX_DIR`, or the configuration's `index_dir`) the directory, or set
`HOME` to an absolute path.

### `scan_not_found`

Exit 3. The path does not exist (or is a symbolic link that leads nowhere: "…
is a symbolic link to nothing"), or the saved scan asked for cannot be found:

- `--scan` names no saved scan: no saved scan's id starts with the prefix (one
  that several share is `usage`), or no index file is at the path (nothing is
  there, or a directory, a socket or a device is; one this user cannot reach is
  [`permission_denied`](#permission_denied)).
- The path is not in the scan `--scan` names: "PATH is not in scan ID, whose
  root is ROOT".
- No saved scan holds the path, or the working directory when none is given:
  under `--no-scan`; for `rescan`, `explain --errors` and `scans --check`; for
  `diff`'s `latest`, which looks for the path `--under` names, else the working
  directory; and for `clean`'s first item.

A file where a directory on the way to the path should be counts as nothing
there. A path spelled with `..` is answered as the path it names, the system
resolving `..`: nothing there is `scan_not_found`, and a directory on the way
this user cannot search, the one `..` leaves included, is
[`permission_denied`](#permission_denied). `explain` resolves `..` in the
path's directory first, as far as that directory can be resolved, and answers
for the path that results, which it names: `closed/../missing`, whose
directory resolves without searching `closed`, is `scan_not_found` from
`explain`, where the other verbs, which ask the system for the path as given,
answer `permission_denied`. A path longer than a
lookup by path takes (1,024 bytes on macOS, 4,096 on Linux), whose directory
is at most 4,096 bytes long, is read a directory at a time, each symbolic link
on the way followed as a lookup by path follows it, and `..` taken back up the
directories read once the one it leaves is found searchable, and is answered
as a shorter path is, from every verb: a directory on the way gone, or a file
in its place, counts as nothing there, and a directory on the way this user
cannot search is [`permission_denied`](#permission_denied). Where the path
ends at a symbolic link, `explain` and `schema`, which speak of the link
itself, answer for the link, never for where it leads. This holds for the path
a root that is a symbolic link leads to (one that leads to a file or a
directory is the exception on macOS, and on Linux at exactly 4,096 bytes,
under [`path_changed`](#path_changed)), and
for each item `clean` and `duscope_delete` are given, by path or by handle. Under a tool call, `duscope_scan` and `duscope_explain`, which read the
path a directory at a time, answer it as [`path_changed`](#path_changed)
instead: a file stands where a directory the path names was.

What to do: check the path, or run the verb without one (its hint says so;
`clean`'s, which needs a path, says to run `clean` again once it is right);
`duscope scans` lists the saved scans with their ids and roots. For `diff OLD latest`, give `--under` the scanned root (or run
it inside the tree). Under `duscope mcp`, where no saved scan holds
`duscope_delete`'s first item, its hint names `duscope_scan`, the tool that
saves a scan, in place of `--save` and `--scan`.

### `permission_denied`

Exit 4. A path the command names cannot be read by this user, whichever verb
or tool reads it: the directory to scan cannot be listed, or the path cannot
be looked up because a directory above it is closed to this user, which holds
for a root that is a symbolic link and for each item `clean` and
`duscope_delete` are given; or a file the command names cannot be read, or
cannot be looked up for the same reason: a file a flag names
(`--exclude-from`, `--ignore-from`, `--classes`, `--trust`), the index file
`--scan` names (and `scans --check`, `diff` and `rescan`), the configuration
file, a table it names, or the file `import` reads. Or a list verb was given
`--strict` and something under the path could not be read, a directory or an
entry ([`partial_read`](#partial_read)); or, through `duscope mcp`,
`duscope_delete`'s plan could not hold open a directory it was given, which
this user may search but not list. `duscope mcp` itself gives it, before it
serves, for a `--roots` directory this user cannot reach; one that does not
exist is [`usage`](#usage).

What to do: name a path you can read, or run duscope as a user who can read
it; the hint names the verb, or under `duscope mcp` the tool. For a file the
hint tells two cases apart: where the file itself is closed to this user, it
gives the `chmod u+r` that lets its owner read it; where a directory above the
file cannot be searched, it names that directory and the `chmod u+x` that
opens it. For the configuration's default file, which nothing on the command
line names, it adds that `--config none` leaves the file unread. Without
`--strict` the list verbs answer with the readable part.

### `io_error`

Exit 1. Reading or writing failed in a way the other codes do not name, and
running the command again may succeed, except where this entry says it will
not (`retryable` false): the root cannot be read for a reason other than
permission (an I/O error, a loop of links), the working directory cannot be
read, a move to the Trash failed for a reason other than a volume without one
(on macOS, no permission, a locked file, or a path too long for the Trash), what
was moved to the Trash could not be shown to be the item, and on Linux could not
be moved back ("… so look in the Trash": another entry may have taken the item's
name just before the move, and is there; for macOS see
[limits.md](limits.md#the-trash-takes-an-item-by-its-folders-id-macos)),
the envelope could not be written to its spill file, or the scan was too large
to hold ([limits.md](limits.md#at-most-4-gib-of-names)). The message names what
failed.

These fail the same way again, so they are not retryable: a scan too large to
hold; a path with a name longer than the system takes (past 255 bytes), or
whose directory is longer than 4,096 bytes, from every verb, the hint naming
those limits; a path that a loop of symbolic links stands in or on the way to,
from every verb; a path that is there but longer than a lookup by path takes
(1,024 bytes on macOS), from `schema`, and from `explain` where no saved scan
holds the path, both of which look it up by path, and from every verb where it
is spelled with `..`, where the walk verbs read the same path without `..` a
directory at a time; a file `import` names that does not exist, is a directory, a socket or
a device that cannot be read, has a name too long, or stands behind a loop of
symbolic links; a `handle.key` in the index directory that is not a key duscope wrote; a
working directory that cannot be read; and an `-o FILE` that is a directory, a
descriptor duscope was not started with, a block device, a disk, a linked
device, or another user's file.

duscope reads the working directory only where a path needs it: a relative
path, index file or file of patterns, or no path where the verb reads the
working directory's tree or its saved scans. A command whose paths are all
absolute runs from a working directory that was removed; one that needs it says
"cannot read the working directory", and its hint says to `cd` to an existing
directory or give an absolute path.

`clean` finds the home and the index directories before it plans, to keep them
([`refused_path`](#refused_path)). A folder on the way to one that cannot be
read, for another reason than that it is not there or not yours to search (a
disk that fails, a name too long), fails the plan: the message names that folder
and what names it (`HOME`, `XDG_CACHE_HOME`, `--index-dir`, `DUSCOPE_INDEX_DIR`
or the configuration), and the hint says what to set.

An output that cannot be written, stdout (a full disk, a quota) or `-o FILE`,
says what to run in its hint: the verb again with `-o FILE` naming a file you
can write; after a verb saved the scan it ran, or read a saved one by its id, a
prefix or `latest`, the verb on that scan, `duscope VERB PATH --scan ID -o
FILE`, which writes the output with no scan run again. A scan read from its
file (`--scan FILE`) is read again by the command run again. Under `duscope mcp`
the hint says to call the tool again.
An `-o FILE` that cannot be written fails this way too, and is left as it was;
[Writing `-o FILE`](#writing--o-file) lists the cases, and a message that names
`.FILE.<…>.part` says that file could not be made.
A spill refuses an index directory whose `out` is a symbolic link, even one to
nothing, before it writes or changes anything: it writes to the index
directory's own folder alone.

What to do: fix what the message names, then run the command again; the hint
says how. For a working directory that cannot be read, `cd` to one that exists,
or give absolute paths. For a scan too large to hold, scan one folder of the
tree at a time.
For a `handle.key` duscope did not write, remove it (duscope makes it again),
then run `duscope explain --json` again for a fresh handle. For a linked `out`, remove the link; duscope makes `out` again. Where it says to look
in the Trash, put back in Finder, or in your file manager on Linux, what you did
not mean to move, then run `duscope clean` again for the item.

### `interrupted`

Exit 130. Ctrl-C stopped the command while it read the tree (a scan's walk, or
the file `import` reads) or while it saved the scan, and no scan was saved. On
the command line it is one line on stderr, `duscope: interrupted`, and no error
envelope. What stdout holds depends on when:

- During the walk or the read, nothing: the result comes after it.
- During the save, for `scan --save`, `rescan` and `import`: the whole
  result, printed before the save began, under `--json` an envelope with
  `"ok": true` whose `scan.id` names no file. Only the exit status and the line
  on stderr say that nothing was saved. A verb that saves the scan it runs as
  well as answering (the list verbs, `summary`, `render`, `view`, `export`,
  `query`) saves it before it prints, so it has printed nothing.

Ctrl-C once such a verb's scan is saved is not `interrupted`: it changes
nothing, as after the walk of a verb run with `--no-save`. The output goes on to
its end, exit 0, and the scan stays saved.

`SIGTERM` and `SIGHUP` stop a save as Ctrl-C does, with the same line on
stderr and the same stdout, but the process then ends by that signal: a shell
reports 143 and 129, not 130. One that comes once the scan has its name ends
the process the same way, the scan saved.

Ctrl-C while `clean` moves items to the Trash or deletes them stops it between
two items: the item under way goes on to its end, and a second Ctrl-C ends the
run at once. `clean` then prints its plan, each item's `outcome` saying what
went (`null` for an item not reached, left where it is), with this error, whose
message counts what went and names what was not reached; on stderr the message
takes the place of the one line.

Under `duscope mcp` a client sees this code from `duscope_delete` when its
input ended before the call acted: nothing was moved; and from `duscope_scan`
when a `SIGINT`, `SIGTERM` or `SIGHUP` stopped its save: nothing was saved,
and the server ends once it has answered. A call that is
cancelled gets no answer, and one past its deadline gets
[`deadline_exceeded`](#deadline_exceeded).

What to do: run the command again; it is retryable, and an agent may run it
again itself.

### `index_write_failed`

Exit 1, and running the command again may succeed. A scan could not be saved:
the index directory cannot be written (permissions, a full disk, a `scans`
that is not a directory, an I/O error). What came before it depends on the
verb:

- `scan --save`, `rescan` and `import`, the saves asked for, save after they
  print, and give this error for every cause: the result was printed, and the
  scan id in it names no file. On the command line the error goes to stderr
  alone, never as a second envelope.
- A verb that saves the scan it runs as well as answering (the list verbs,
  `summary`, `render`, `view`, `export` and `query`, when no saved scan holds
  the path) saves before it prints. Where the index directory had no room or no
  leave for the save, it answers all the same, with
  [`index_not_saved`](#index_not_saved). Any other failure is this error, and
  nothing was printed: the error is the answer, the error envelope under
  `--json` (`export` takes no `--json`), an `error` line under
  `--format ndjson`, and two lines on stderr otherwise; an `-o` file is left as
  it was. `view` gives it before it takes the terminal.
- With no index directory there is nothing to write: `scan --save`,
  `scan -i --save`, `rescan` and `import` give [`usage`](#usage) instead,
  before they walk or read anything, and a verb that scans when no saved scan
  holds the path saves nothing, with [`index_not_saved`](#index_not_saved).

Under `duscope mcp` the error replaces the result, so a client never holds an
id that names nothing.

What to do: give `--index-dir` (or `DUSCOPE_INDEX_DIR`) a writable directory,
or set `HOME`; the hint names the verb to run again. `rescan` also looks for
the saved scan in the index directory, so its hint names that scan by its file,
`--trust FILE --scan FILE`, which it reads wherever `--index-dir` points. To
scan without saving: `scan` without `--save`, or `--no-save` on a verb that
scans when no saved scan holds the path (the list verbs, `summary`, `query`,
`export`, `render`, `view`). `rescan` and `import` always save.

### `index_corrupt`

Exit 5. A saved scan's file is damaged: SQLite cannot read it, or its rows do
not hold the layout duscope writes ([index-format.md](index-format.md)). A verb
checks only the rows it reads, so a file damaged elsewhere can answer with no
warning. `clean` also refuses a scan that has no row for an item where the
item's folder shows that one is missing, or where the item's handle was read
from that scan. A row that is wrong but possible, such as a name that became
another name, looks like a tree that has changed, and neither a verb nor
`--check` can tell. `clean` then plans the item as one made or changed since
the scan: what it frees is an upper bound, and a `--from` handle to a path the
scan no longer holds is refused. `duscope scans --check SCAN` reads the whole
file: SQLite's `PRAGMA quick_check`, then every row of `dirs` and `files` held
to the layout, each directory's totals, counts and newest time to the rows of
its subtree, `type_stats` to the files, and every name below the root to a name
a directory lists, before it compares the tree ([`index_stale`](#index_stale)).
The message names the first row that fails. When duscope looks for the newest
saved scan it passes over a file it cannot open, and `duscope scans` names such
a file on stderr.

A saved scan is opened once and only as a regular file: a FIFO, a device or a
symbolic link in its place is refused unopened (`it is not a saved scan's
file`), and a file SQLite takes more than 10 s to open is refused too (`it
could not be opened in time`). On macOS a file the system does not name by
its descriptor is refused (`the system did not name the file it checked`).
On Linux, while 1,024 earlier opens still wait on FIFOs put in place of saved
scans, every open is refused at once (`an earlier open of a saved scan is
still waiting`) until they end or the process restarts; such a scan is passed
over as above, so a verb not given `--scan` may scan the tree or answer
[`scan_not_found`](#scan_not_found), and the MCP server's tools answer
`scan_not_found`, for a scan named by its id too. A read that needs more
than the 256 MiB of memory SQLite is held to fails, saying so; no read of an
honest scan comes near it.

The list verbs, `scan --reuse` and `diff` under `--format ndjson` or `--plain`
write each row as they read it. A read that fails after the first rows ends
them there: the rows written before it are whole, and none is written from the
failed read or after it. `ndjson` then has no `end` line, and an `error`
line, the error envelope, follows on stdout in its place; `--plain` has no trailer, so the
output ends with the last row read, the error is on stderr, and exit 5 is the
only sign ([limits.md](limits.md#a-stream-cut-short-has-no-end-line)).

Each read of the file stops after a number of steps drawn from the pages it
holds on disk ([index-format.md](index-format.md#what-duscope-opens)). A file
whose blocks on disk hold fewer than an eighth of the pages it claims, and
whose data fill fewer than half of them, is refused as it opens (the message
says `it claims N pages ..., but the data it holds fill M`), and
a read of one that holds fewer than it claims stops at the pages it holds
(`it claims N pages, but its blocks on disk and the data it holds give M`).
Every page of a saved scan is written, so such a file
is sparse or planted, and the hint says to remove it and scan again. Its
second clause is for the rare filesystem that has not yet counted the blocks
of a file saved seconds ago and does not tell where its data lie: run the
command again once it has; a file that fails the same way after that is not
a scan duscope wrote.

What to do: remove the file (`scans/<id>.db` in the index directory) and scan
the tree again, `duscope scan --save PATH`.

### `index_version_mismatch`

Exit 5. The saved scan was written in an index format whose major version this
duscope does not read: it reads `index_version` 3.x
([index-format.md](index-format.md)), and the file is of another major version,
written by an older or a newer duscope. v0.4.x and the releases before it save
2.x scans.

What to do: scan the tree again with this duscope, or read the file with the
duscope that wrote it. A scan named by `--scan` gets this error; `latest`
passes over such a file, and where it then finds no scan, a `scan_not_found`
message says how many of an older index version it skipped. `duscope scans`
counts them, and `duscope scans --prune` removes the scans of an older index
version (not those of a newer one).

### `untrusted_index`

Exit 1. `--scan` names an index file outside the index directory. An index file
is data from whoever wrote it, so duscope reads one from elsewhere only when
`--trust` names it ([SECURITY.md](../SECURITY.md)).

The same rule refuses an index directory whose `scans` is a symbolic link, even
one to nothing, before any saved scan is listed, read or saved there: the saved
scans it leads to are outside the index directory. A save asked for that is
refused so comes after the output, as a failed one does
([`index_write_failed`](#index_write_failed)): the output stands, and the scan
id in it names no file. A verb that saves its scan as well as answering is
refused before it prints. The index directory itself may be a link.

What to do: if you trust the file, run the command again with
`--trust FILE`, as the hint spells it. For a linked `scans`, move the folder it
leads to into its place; or point `--index-dir` (or `DUSCOPE_INDEX_DIR`) at a
directory that holds that folder as its `scans`; or link the whole index
directory to such a directory instead.

### `index_stale`

Exit 1, from `duscope scans --check` only: a directory of the tree changed since
the saved scan was taken (an entry added, removed or renamed in it, for one),
and the line on stderr names the first. The file itself is sound. Stdout holds
the check's row (`structurally_stale: true`), under `--json` in an envelope
with `"ok": false` and no `error` object; the error and its hint go to stderr.
What the check sees and misses is in
[limits.md](limits.md#scans---check-sees-structure-not-contents).

What to do: the command in the hint, `duscope rescan`, or for an import
`duscope scan --save` of its root.

### `incompatible_scans`

Exit 2. `diff` was given two saved scans with different roots and no `--under`,
or an `--under` path that one of them does not hold.

What to do: give `--under` a path both scans hold.

### `invalid_cursor`

Exit 2. `--cursor` is not a cursor duscope gave, or it pages another scan or
another query: the verb, path, depth, sort and filters must be those of the
command that returned it. The size kind (`--size`), the zone a bare `--since`
or `--until` date is read in (`TZ`), and the `[caches] extra` table's contents
must be the same too; a cursor an earlier duscope wrote, and one that counts
more rows before its page than the list holds, are refused as well.

What to do: run the command without `--cursor` for the first page, then page
with the `next_cursor` it returns.

### `unknown_field`

Exit 2. `--fields` names a field the verb's rows do not have; the message lists
the ones they have.

What to do: `duscope VERB --fields help` lists them.

### `sql_denied`

Exit 1. `query --sql` refused the statement: it is not one read-only `SELECT`
over the tables `duscope schema` lists, or it passed one of the limits
`query --sql` sets, which the message names: its length (100,000 bytes), the
memory it needs (256 MiB), a value's length or that of a row SQLite sorts or
stores, its sort key counted (1,000,000 bytes, one message for both), a
pattern's length, its columns, terms or nesting, or the program SQLite
compiles it to (between about 25,000 and 43,000 instructions, by the
statement and the platform; SQL QUERIES in `duscope man` lists them all).

What to do: rewrite it as one `SELECT` of those tables, or a smaller one;
[index-format.md](index-format.md) describes them.

### `sql_timeout`

Exit 1, and running it again may succeed. The statement ran past `--timeout`
(5 seconds by default, 60 at most). It was answered then, or a quarter of a
second after, and interrupted, which ends it within a tenth of a second as
measured (14.8 ms past the deadline at most, with a busy loop on every core of
a Linux x86_64 host; [SECURITY.md](../SECURITY.md#limits-on-memory-and-time))
unless a function's call was under way: that runs to its end, which can take
several minutes, up to about eight on arm64 macOS and fifteen on Linux x86_64.
Under `duscope mcp` the calls after it wait for it to end, and one still
waiting at its own deadline, even a scan, is answered without having run (see
[`deadline_exceeded`](#deadline_exceeded)).

What to do: narrow the statement (a subtree with `under(id, :root_id)`, a
`LIMIT`), or give a longer `--timeout`.

### `not_available`

Exit 2. What was asked cannot be done here: duscope runs on Linux and macOS
only; or `rescan --incremental` was asked where only a full read would do, which
on Linux is always, since Linux keeps no change history, and on macOS when a
check of the history fails (the message gives the reason). A check of cost alone
never refuses it: `--incremental` replays the history even where reading the
whole tree would be quicker, which `rescan` without it does
(`fallback_reason: replay_slower`).

No one can make it available here (`fixable_by` none), except for
`rescan --incremental`, where the agent can run the command another way
(`fixable_by` agent), as below.

What to do: `duscope rescan` without `--incremental` reads the whole tree, and
`duscope diff OLD latest --under ROOT`, with `OLD` the saved scan's id and
`ROOT` its root, shows what changed.

### `not_compiled`

Exit 2. `--treemap pixels` needs the `pixels` feature, which no prebuilt package
has.

What to do: `cargo install duscope --locked --features pixels` (Rust 1.90 or
later), or `--treemap always` for the map in cells.

### `confirmation_required`

Exit 1. `clean` without `--yes` is a plan, and it says so with this code:
nothing was moved or deleted. On a terminal, unless `--json`, `--plain` or
`--no-input` is given, it shows the plan and asks for `yes` once; another answer
ends here too. What was typed or pasted before the question is no answer to it:
it is discarded, until the terminal has been quiet for a moment. So, on a
terminal in its usual line mode, is a `yes` with another line right behind it,
which a paste has and a person's answer does not. A terminal that goes on
receiving input for a second is not asked at all: a warning says so, and nothing
moves.

What to do: review the plan, then run the same command with `--yes`, or answer
the question once it is shown.

### `refused_path`

Exit 1. `clean` refused an item. A refusal in the plan stops the run, unless
`--skip-refused`, before anything is moved or deleted; one met while acting
(below) fails that item alone, and the items moved or deleted before it stay
so. Each item the plan refuses gives its `reason`:

- `symlink`: the item is a symbolic link.
- `firmlink`: the item is a macOS firmlink.
- `mount_point`: the item is a mount point, or, for the Trash, a directory with
  a mount point anywhere under it, or one where the mount table cannot be read:
  a move would take the mounted volume into the Trash. On Linux a file of an
  overlayfs mount is refused this way where the system cannot tell whether it
  is the root of a mount
  ([limits.md](limits.md#overlayfs-what-the-trash-cannot-take-linux)).
- `root`: the item is the saved scan's root, or `/`.
- `outside_root`: the item is not under the saved scan's root.
- `home`: the item is the home (`HOME`, a relative one from the working
  directory), or a directory that holds it, under this name or another (a bind
  mount), or that holds a symbolic link on the way to it. A home behind a folder
  you may not search may be there, and counts
  ([limits.md](limits.md#a-home-that-clean-cannot-tell-is-in-an-item)).
- `index_dir`: the same of the index directory; and something in it: the saved
  scans, the key of the handles and the spilled answers are there. The default
  index directory is refused too when `--index-dir`, `DUSCOPE_INDEX_DIR` or the
  configuration names another, and so is the one that holds the saved scan the
  plan is made from. So `~/Library/Caches` (on Linux `~/.cache`) is refused once
  duscope has saved a scan there. A saved scan copied to a folder called `scans`
  with no `handle.key` beside that folder is refused, and so is the folder, but
  not the other files there.
- `read_only_volume`: the item's volume is mounted read-only.
- `hard_linked_folder`: the item is, or holds, a folder with more than one hard
  link (HFS+, as Time Machine makes): its other links keep the folder, so a
  move to the Trash frees nothing of it, and `--permanent`, which empties a
  folder before it removes it, would empty it under every link
  ([limits.md](limits.md#a-folder-with-several-hard-links-hfs-macos)).
- `expectation_mismatch`: under `duscope_delete`, the item frees other than the
  client expected ([`expectation_mismatch`](#expectation_mismatch)).

While acting, the Trash refuses a directory that the mount table, read again
just before its move, lists a mount point in, or cannot be read for; and
`--permanent` stops at a mount point, a btrfs subvolume, a directory it
cannot tell is not a mount point, or a folder with more than one hard link,
under an item: that item fails `refused_path`, and what was removed before it
stays removed. An item that is refused only as the plan is made again after the
answer fails the same way, with its `reason`, and the others go. Under
`duscope mcp`, a path outside `--roots`, or longer than 4096 bytes, is refused
with this code ([mcp.md](mcp.md#the---roots-rule)). `scans --prune` refuses an
index directory whose `scans` or `out` is a symbolic link, before it removes
anything: it removes saved scans, temporary files and spills from the index
directory's own folders alone. `agent --skill` refuses a folder below `--dir`,
or a skill file, that is a symbolic link, before it writes anything.

A refusal of `clean`'s, in its plan or while acting, is the person's to settle
(`fixable_by` user), in the envelope and in each item's error alike; one of
`duscope mcp`'s `--roots` rule is the client's (`fixable_by` agent).

`--skip-refused` with every item refused is this error too: there is nothing
left to act on.

What to do: `--skip-refused` acts on the other items. For a directory refused
because it holds the home or the index directory, name the items inside it
instead; `duscope scans --prune` removes saved scans. `duscope_delete` takes no
such parameter: its message names the refused items by their place in `items`,
with each one's reason, and its hint says to call the tool again without them.
For a mount point met while acting, unmount it first, as the hint says. A btrfs
subvolume is a mount point to `clean`, but one that is not mounted on its own
cannot be unmounted: for one under an item, the hint names
`btrfs subvolume delete`, which deletes it
([limits.md](limits.md#a-btrfs-subvolume-is-a-mount-point-to-clean-linux)).
For `scans --prune`, remove a linked `out`; duscope makes `out` again when it
next spills. For a linked `scans`, put the folder it leads to in its place, or
take another way [`untrusted_index`](#untrusted_index) gives: removing the link
instead leaves the saved scans in that folder unread. For `agent --skill`, remove
the link, or give `--dir` a folder that holds none.

### `expectation_mismatch`

Exit 1. The plan frees bytes not within 1% of `--expect-bytes`, or an item could
not be read whole, so what it frees is unknown: nothing was moved or deleted.

After `yes` at `clean`'s question, or in the viewer's mark pane, the plan is
made again before anything moves, and this code says that what it frees
changed while the question waited: past 1% of what the plan showed, or of
`--expect-bytes`. An item that could not be read whole, whose figure is not
known, is held by itself, by its bytes on disk. The message names the items
whose figures changed
([limits.md](limits.md#what-is-checked-between-the-question-and-the-move)).
Run `duscope clean` again to plan what is there now.

Under `duscope mcp`, `duscope_delete` holds each item to the figure the client
gives with its handle, and refuses with this `reason` an item that frees other
than that within 1%, one that could not be read whole, and a directory the
saved scan did not measure whole, whatever the figure: one made since the
scan, one it did not enter, or one holding a directory it did not enter that
has bytes under it. Such a directory's bytes come from the plan's own walk,
which no figure from the scan can vouch for. When these are the only
refusals, the call fails with this code, and its message names each such item by
its place in `items`; otherwise `refused_path`.

What to do: run `duscope clean` without `--yes` and review the plan; when the
tree changed since the figure was taken, take the figure again. For a directory
the saved scan did not measure whole, rescan the tree that holds it
(`duscope_scan`, or `duscope rescan`), then call `duscope_explain` again for a
handle and its bytes.

### `trash_unavailable`

Exit 1. An item's volume has no Trash duscope can use, and the item was left
where it is: on macOS a volume that has no Trash, or that cannot name a folder
by its id, as FAT32, exFAT and UDF cannot
([limits.md](limits.md#the-trash-takes-an-item-by-its-folders-id-macos)), or
an item that iCloud keeps in sync, or another provider for which macOS names
that provider's own Trash, which duscope's move would take out of the
provider's folder, or an item duscope cannot tell apart from one, where the
account's home folder cannot be found, is a symbolic link, or holds no Trash
folder (`.Trash`)
([limits.md](limits.md#items-icloud-keeps-in-sync-stay-where-they-are-macos)); on
Linux, for an item off the home Trash's filesystem, a volume whose `.Trash/<uid>`
or `.Trash-<uid>` at its top can be neither used nor made: one that is another
user's, or that others may write, is not used, and the message says why
([limits.md](limits.md#a-volumes-own-trash-linux)). Where neither
`XDG_DATA_HOME` nor `HOME` names a home Trash as an absolute path, every item
goes to its volume's own Trash, and the message says so when that one cannot be
used either. On Linux duscope only ever renames an item into a Trash on its own
filesystem, never copies it.
On an overlayfs mount, a directory from a lower layer cannot be renamed into
the overlay's Trash unless the overlay uses `redirect_dir`
([limits.md](limits.md#overlayfs-what-the-trash-cannot-take-linux)).

What to do: where the message says that the volume cannot name a folder by its
id, move the item to the Trash in Finder, if its volume has one. Where it says
that a provider keeps the item in sync, move it to the Trash in Finder, which
puts it in the provider's own; `--permanent` deletes it on every device the
provider syncs. Where it says that the account's home folder cannot be found,
duscope could not find the home the user database records for the account
(the database out of reach, or the folder gone), without which it cannot tell
a provider's item apart: move the item to the Trash in Finder. Where it says
that the home folder is a symbolic link, the user database records a link to
the home rather than its folder, through which macOS sees no provider's folder:
move the item to the Trash in Finder, or have the account's record name the
folder itself. Where it says that the home folder holds no Trash folder, macOS
names no Trash for any item on the home's volume, without which duscope cannot
tell a provider's item apart: move the item to the Trash in Finder. Where it
says that neither
`XDG_DATA_HOME` nor `HOME` names a home Trash, set `HOME` (or `XDG_DATA_HOME`)
to an absolute path and run `duscope clean` again. Where it says that a
directory of the volume's Trash may be written by other users, or is not one
you may read, write and search, make `.Trash-<uid>` (or `.Trash/<uid>`) at the
volume's top, and its `files` and `info`, yours alone (`chmod 700`); where it
says that the Trash is another user's, its owner or an administrator can remove
it. Otherwise `--permanent` deletes the item instead, as the hint says; only
when you mean it. On an overlayfs mount it deletes a lower
layer's item from the overlay only: the lower layer keeps its bytes. Under
`duscope mcp`, `duscope_delete` moves to the Trash and nothing else, so its
hint names no flag: it leaves the entry to the person.

### `handle_invalid`

Exit 1. The `--from` handle is not one this duscope issued: it is garbled, or
the key that signed it (`handle.key` in the index directory) was removed or is
another index directory's. Or it expires later than a handle made now would, by
more than the minute left for a clock set back a little: the clock was ahead
when the handle was made, or has been set back since, and how old the handle is
cannot be told.

What to do: run `duscope explain --json` on the path again for a fresh handle.

### `handle_expired`

Exit 1. The `--from` handle is more than 15 minutes old.

What to do: run `duscope explain --json` on the path again for a fresh handle.

### `path_changed`

Exit 1. The path of a `--from` handle no longer holds what `explain` examined:
another file or directory is there (another device and inode), or the same one
changed since the saved scan. Or, for an item named by its path, the plan met a
symbolic link or a file where a directory on the way to it should be, or the
item changed while the plan read it. With `--scan` too, a file where a directory
on the item's path should be is answered so, not as `scan_not_found`.

An item found so while planning, named by a handle or by its path, stops the
run: nothing is moved or deleted.
While acting, an item named by path or by handle fails this way too, alone,
when it has gone from its path or been replaced since the plan ("… is not what
the plan saw"): it is left where it is, and the other items are still moved or
deleted. Under `--permanent`, a directory on the way to the item that is no
longer the one the plan saw leaves the item whole; a change under a directory
being deleted ("… changed while … was being deleted, so the deletion stopped
there") leaves what was deleted before it deleted, and counted in
`freed_bytes`.

On an overlayfs mount without `index=on`, a file from a lower layer with more
than one hard link fails this way the first time it is moved to the Trash: its
copy-up makes it another inode
([limits.md](limits.md#overlayfs-what-the-trash-cannot-take-linux)). The
copy-up is done by then, so the same `clean` run again on the item's path
moves it; a handle still names the inode it had, and needs a new one, as
below.

Under `duscope mcp`, `duscope_scan` and `duscope_explain` answer it too: for a
path that changed while they read it, and for a path where a file or a
symbolic link stands in the place of a directory it names. On the command
line a file there is [`scan_not_found`](#scan_not_found), as nothing is at the
path, and a link there is followed.

A root that is a symbolic link whose path is longer than a lookup by path
takes (past 1,024 bytes on macOS, exactly 4,096 bytes on Linux) and that leads
to a file or a directory answers it too, from every walk verb: a scan follows
no link it cannot look up by path, so nothing is scanned. One that leads
nowhere, under a directory this user cannot search, or into a loop of links
answers as a shorter root link does.

It is retryable where the same command may pass when run again: an item named
by its path that was replaced while the plan read it, or that failed this way
while `clean` acted, and a path that changed while it was read. It is not
retryable where the same command meets the same thing again. A handle's
`path_changed` (another entry at its path, the same one changed since the
saved scan, or a file where a directory on the way was) is answered on every
run with that handle, which names what the saved scan saw: it needs a new
handle, from a scan of what is there now and `explain` again. And a path that
a symbolic link or a file stands in now, where a directory was, is read the
same way again, so the path itself must change: under `duscope mcp` a root
that is a symbolic link, which `duscope_scan` reads as the link without
following it, whether it leads to a directory, to nothing or to a loop of
links; and a root link too long to look up by path (past 1,024 bytes on
macOS, exactly 4,096 bytes on Linux), which a scan never follows. Name the directory the link leads to instead.

What to do: for an item named by path, check the path, then run `duscope clean`
on what is there now: again on the same path where the change has passed, or on
the file that stands in a directory's place. For a handle, rescan the tree that
holds it (`duscope rescan`), then run `duscope explain --json` again for a
handle of what is there now; under `duscope mcp`, `duscope_delete`'s hint names
the tools for it, `duscope_scan` and `duscope_explain`.

### `deadline_exceeded`

Exit 1, under `duscope mcp` only: a tool call ran past its deadline
(`duscope_scan` 10 minutes, the other tools 30 seconds), and a scan stopped
then saved nothing ([mcp.md](mcp.md#limits)). Or, as its message says, the
call never ran: every call waits, within its deadline, for a `duscope_query`
statement that runs on after its own answer, since the two would share one
memory limit, and the statement had not ended. A statement interrupted at its
deadline ends within a tenth of a second as measured (14.8 ms past the
deadline at most, with a busy loop on every core of a Linux x86_64 host), but
one inside a function's call runs to the call's end, which can take several
minutes, up to about eight on arm64 macOS and fifteen on Linux x86_64, so even
a scan can be answered this way.

It is retryable, and the client may fix it itself, with a smaller directory or
once the earlier statement has ended.

What to do: call the tool again on a smaller directory, or run the command in a
terminal, where no deadline applies but `duscope query`'s `--timeout`. For a
call that did not run, call it again once the earlier statement has ended.

## Other messages

Some lines on stderr carry no code:

- `duscope: warn: the saved scans are not private: …`: the index directory, its
  `scans` directory or an index file can be read by other users, or belongs to
  another user, and the saved scans name every path they measured. Where the
  mode is the cause, the line names the `chmod` that makes them private again.
- `duscope scans` writes a `duscope: warn:` line for each file in the index
  directory it cannot read as an index, and lists the others (see
  [`index_corrupt`](#index_corrupt)); one more line counts those of an older
  index version, with the hint to scan again
  ([`index_version_mismatch`](#index_version_mismatch)).
- `duscope: warn: no handle: …`: `explain --json` answered with a null
  `handle` and nothing in `warnings`, because the path has changed since the
  saved scan (another kind, or for anything but a directory another
  modification time), or the handle key (`handle.key` in the index directory)
  cannot be read or made. A path that is gone gets no handle either, and no
  line. Under `duscope mcp` the line reaches only the server's log, never the
  client. To get a handle, rescan the tree (`duscope rescan`), then run
  `explain --json` again.
- `duscope: warn: cannot read the volume PATH is on: …; the scan records no
  volume for it`: the filesystem of the path given to scan could not be read
  (the call that describes it failed, with the error after the colon). The scan
  goes on and its totals stand, but it names no filesystem for the path:
  `scan.fs_type` is null.
- `duscope: warn: building the indexes failed (…): building the file again with
  the sort in memory`: while a save built the index file, SQLite could not
  make or write its temporary sort file (the temporary directory full, or none
  writable), so the save started over with the sort in memory, which costs
  memory in place of disk. To give the file room, set `SQLITE_TMPDIR` to a
  directory that has it; [SECURITY.md](../SECURITY.md#3-index-files) says where
  the file goes otherwise and what it holds.

## Writing `-o FILE`

`-o FILE` writes a command's output whole or not at all. Unless FILE is a FIFO,
a terminal or another character device, or names one of duscope's own
descriptors (below), duscope writes the output to `.FILE.<…>.part` beside FILE
(its pid and random digits in place of `…`, the name cut short where FILE's is
near the longest a folder takes), and renames that over FILE once the output is
whole. So the file a link at FILE leads to is never written, and a command that
fails leaves FILE as it was. What follows from it:

- **FILE appears only at the end.** It is made or changed when the output is
  whole, so `tail -f FILE` sees nothing until then, and then still follows the
  old file. To watch the output as it comes, write it to stdout instead
  (`duscope top ~ --format ndjson > FILE`).
- **The folder must take a new name.** A message that names the `.part` file
  says it could not be made: its folder is not there, or you may not make a
  file in it, even where you may write FILE. Make FILE in a folder you may
  write.
- **A FILE you may not write is refused** (`Permission denied`), by every verb,
  `export` and `render` included, which used to replace it: the open that would
  write it is refused, and duscope takes no way around a refusal. Change its
  mode, or remove it, if you mean to replace it.
- **A FILE that is a mount point** (a file bind-mounted into a container)
  cannot be replaced: the rename fails with `Resource busy`. Mount its folder
  instead, or write to stdout.
- **A disk is refused** (`it is a block device`, or `it is a disk` for a raw
  disk: macOS's `/dev/rdiskN`; on Linux the raw driver's `/dev/raw/rawN`, SCSI
  generic `/dev/sgN`, whose write is a SCSI command to the device, and MTD's
  `/dev/mtdN`, whose write is the flash's), named or through a link, for root
  too: no output means anything over a disk's first blocks. A tape is written,
  as it is meant to be. `bsg` and NVMe generic devices (`/dev/bsg/…`,
  `/dev/ng0n1`) take no write, so the command fails at its first write. On
  macOS, where `/dev` cannot be listed (a sandbox), a raw disk cannot be told
  from another device, so each is refused (`cannot list /dev to tell whether it
  is a disk`): write to `-o /dev/stdout`, or redirect.
- **Another user's FIFO or file is refused through a link, and in a shared
  folder** (`it is a link to another user's FIFO`, `it is another user's
  FIFO, in a shared folder`, and the same with `file`). Through a link: FILE
  is a symbolic link to it, wherever it lies and whoever made the link or
  owns FILE's folder, so a link of your own to a colleague's file or FIFO is
  refused too, which earlier versions replaced or wrote through, and so is a
  link to a FIFO or file of the folder's owner: name that FIFO or file itself
  instead, outside a shared folder. In a shared folder: FILE names it in a
  folder that is sticky and others may write, as `/tmp` is, so someone else
  chose that name before you, and would receive the output or could read it.
  A FIFO is refused there whoever owns the folder, as anyone who may make
  names in it could have put its owner's FIFO at FILE; a file of the
  folder's owner is not, but the sticky bit keeps you from replacing it. To
  write into a FIFO the folder's owner keeps there, have it kept in a folder
  that is not shared, or let the shell open it (`--json > FIFO`, or
  `-o /dev/stdout > FIFO`). Choose a name of your own, or a folder of your
  own, or point your link at a file of your own.
- **`Operation not permitted`, in a shared folder:** someone else put an entry
  of theirs at FILE after duscope opened it, and the folder's sticky bit kept
  the finished output from being renamed over it. Nothing was written, and the
  `.part` file is removed. Choose a name of your own, or a folder of your own.
- **A device through a link in a shared folder is refused** (`it is a link to
  a device, in a shared folder`): FILE, in a sticky folder its group or every
  user may write, such as `/tmp`, is a symbolic link to a terminal,
  `/dev/null` or another device, a link of your own included, which earlier
  versions wrote through. Anyone who may make names there could have put the
  link at FILE, and a terminal they hold would get the output; the device's
  owner is not asked, as on macOS anyone may hold the other end of some of
  root's terminals. Name the device itself (`-o /dev/null`, `-o "$(tty)"`),
  write to `-o /dev/stdout` or redirect, or keep the link in a folder that
  is not shared. There any device but a disk is written, however FILE
  reaches it. A device FILE no longer names once it is opened is refused too
  (`it is a device, no longer at that name`).
- **How this compares with Linux's settings.** duscope reads FILE itself and
  its folder as you named it, never the folder a link leads to nor who made
  the link, and refuses whatever `fs.protected_fifos`, `fs.protected_regular`
  and `fs.protected_symlinks` are set to, on macOS and for root as well. Those
  settings describe Linux's own rules. The first two meet only an open that
  may create the file, and duscope's open does not; their rule reads the
  folder the links lead to: at 1, systemd's default, it refuses another
  user's FIFO or file in a sticky folder every user may write, and at 2 in
  one only its group may write too, but never the FIFO or file of the
  folder's owner; it also refuses another user's device or socket in a sticky
  folder every user may write, but not the folder owner's. So duscope refuses
  another user's FIFO or file wherever that rule does at 2, and through every
  link besides, and the folder owner's FIFO, which that rule allows. For a
  device it asks no owner: it refuses one that FILE, in a shared folder, one
  only its group may write included, reaches through a link, whoever owns the
  device or made the link, and writes one named there, as only root can make one
  that opens; a socket cannot be opened. `fs.protected_symlinks`, at 1, follows
  a link in a sticky folder every user may write only when you or the folder's
  owner made it; duscope follows a link someone else made at FILE to a FIFO of
  yours.
- **A folder is shared by its mode.** A sticky folder that only an ACL lets
  others write (on macOS, `chmod +a "group:staff allow add_file"`) is not
  seen as shared, so another user's FIFO named there, or a link there to a
  terminal, is written through. Let its mode say who may write it.
- **A FIFO nobody reads yet is waited for.** duscope never waits inside an
  open of FILE, other than of one of its own descriptors (below): it tries
  again after a short pause, at most a tenth of a second, until a reader
  comes or the run is stopped, as long as the FIFO it finds is one it may
  write, and decides each open by what it reached. Someone who can place names
  at FILE can keep it waiting, as with earlier versions, but in a shared folder
  cannot get a byte through any FIFO but yours. `kill` ends the wait, and so
  does Ctrl-C, except once the walk of `scan`, `import` or a verb that scans
  first is over.
- **FILE is a new file.** It gets the mode any new file gets, or, when FILE
  reached a file of yours, that file's permission bits. It gets the bits your
  umask would take away only when FILE itself was that file, under its only
  name, in a folder that is not shared: through a link at FILE, when the
  file has another name too, or in a shared folder, such as `/tmp`, it gets
  those bits less your umask, as someone else may have chosen which file it
  is (set the mode after the command to widen it). It does not keep FILE's
  owner, group, ACL, extended attributes or file flags. An ACL entry that
  kept someone from reading FILE goes with it, so set it again after the
  command; one that denies deleting FILE makes the command fail. A symbolic
  link at FILE, yours too, is replaced by the output rather than followed
  (when it leads to a file of yours; to another user's, it is refused,
  above), and other hard links to the old file keep the old contents.
- **A command stopped while it writes** (Ctrl-C, except during `scan`,
  `import` and a verb that scans first, such as `top DIR` with no saved scan,
  which finish their output once their walk is over; `kill`; or `kill -9`,
  which no program can answer) leaves FILE as it was and `.FILE.<…>.part`
  beside it, holding part of the output. Remove it; nothing else uses it.

`/dev/stdin`, `/dev/stdout`, `/dev/stderr`, `/dev/fd/N` and `/proc/self/fd/N`
name duscope's own descriptors, spelt with extra `/` or `.` too (`/dev//stdout`,
`/dev/./stdout`) but not with `..`: the output is written through the
descriptor, onto whatever the shell opened there, a file included.
A descriptor the shell did not hand duscope is refused: `-o /dev/fd/3` without
`3>` fails as a closed descriptor does. A link of your own to one of these names
is any other FILE: it is replaced when the descriptor is open on a regular file
of yours, followed and written through when it is a pipe, or a terminal or
another device outside a shared folder, leaving that descriptor's flags as they
were, and refused when it is another user's FIFO or file (on Linux, a pipe
another user made too), or a terminal or another device and the link is in a
shared folder, all of which `-o /dev/stdout` itself still writes through. On
Linux these names open the file again, to append, and an open of a FIFO that
nobody reads any more waits for a reader. `-o /dev/stdout >> FILE` adds to
FILE, where earlier versions emptied it first, and `-o /dev/stdin < FILE` adds
the output to FILE when you may write it. That open has its own offset, so with
stderr on the same file (`-o /dev/stdout > FILE 2>&1`, or
`-o /dev/stderr 2> FILE`) duscope's own lines on stderr can land over the
output: open the file with `>>` instead (`>> FILE 2>&1`, `2>> FILE`).
