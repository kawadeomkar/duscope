---
name: verify-clean-plan
description: Model-check duscope's clean with TLC. It proves, for every interleaving within the configs' bounds of clean's system calls with another program's renames, link swaps, mounts and reused inode numbers, that between the plan and the act clean removes at an item's name, and moves to a Trash, only the entry with the plan's device and inode, or one that took its name after clean's last compare (a move of one is undone, or answered by a message that says to look in the Trash); that no entry that fails a compare is moved, whatever clean then answers; that what --permanent removes under a folder item it reaches through descriptors, never through a link or across a mount; that nothing else, nothing already in the Trash and no mounted volume is removed or moved to the Trash; and that a refused or changed item stays where it is, but for the windows docs/limits.md and SECURITY.md state. Use before merging any change to crates/duscope-core/src/clean.rs (the plan, the re-check, trash, no_mount_in, delete), crates/duscope-walk/src/platform/posix/unlink.rs or the calls it makes in posix/mod.rs (OPEN_DIR, open_with, lstat_at, list_names), platform/linux/trash.rs, platform/macos/trash.rs, or the mount-table reads clean uses (fd_path, mount_point_under).
---

# Verify that clean moves and removes only what it planned

## The promise, and the harm when it breaks

**Property.** Between the plan and the act, whatever another program renames, swaps for a symbolic link,
mounts or unmounts: `clean` moves to a Trash, or removes at an item's name, only the entry whose device and
inode are the ones the plan saw for that item. It reaches that entry's folder from `/` without following a
link. What `--permanent` removes under a folder item it reaches through that folder's descriptors, never
through a link and never across a mount. It removes nothing else: none of the user's other entries, nothing
already in the Trash, nothing on a mounted volume, and a move to the Trash removes nothing at all. A move to
the Trash takes no mounted volume with it. An item refused, gone or replaced stays where it is. Each of the
windows the documents state is allowed, and `check.sh --limits` shows TLC finding each one:
- an entry that took the item's name is moved to the Trash, and the answer says to look there: Linux's
  "could not be moved back" (SECURITY.md, "Deletes"), and macOS's first two moments (docs/limits.md, "The
  Trash takes an item by its folder's id");
- the `rename_noreplace` fallback replaces an entry made under its name between its `lstat` and its rename
  (docs/limits.md, "The Trash on NFS, 9p and FUSE");
- a volume mounted in a folder item after the act read the mount table goes to the Trash with it, and so does
  one mounted before, when a folder on the item's path was renamed while the table was read (docs/limits.md,
  "Inside a folder, clean checks what it reads");
- `--permanent` removes, by the item's name, what took that name after its check: another file or link, or an
  empty folder in the place of the item it has just emptied (the same section).

The same section of docs/limits.md states one more, for a folder that gains a hard link while `--permanent`
empties it, which the model leaves out ("Scope").

For a move to the Trash, the promise has two halves. What is *left* in the Trash is the planned entry, or the
answer says to look there, and the model accepts that answer whenever it comes. What is *moved*, even for an
instant and whatever clean then answers, is the planned entry or one that took its name after clean's last
compare before the move (Linux: `rename_checked`'s `checked()`; macOS: `entry_id`'s inode): no entry that fails
that compare is moved (`MovesOnlyCompared`). So the compare is verified in itself, and not only what the look
after the move makes of it.

**What the other program may do.** The property holds against another program held to more than the code's
own comments assume. Besides the folders each config lets it write ("Scope" has the rest):
- it writes the item's folder, or `/`, and also mounts a volume inside the item, in `mounts-renamed` (the
  Trash) and `permanent-name` (`--permanent`), both on Linux; no macOS config lets it do both for the Trash,
  nor write the item's folder under `--permanent`;
- under `--permanent` it mounts its volume on the item or inside it; for the Trash, only inside the item or
  on a folder of its own;
- it adds entries to the Trash only in `fallback`, and never moves or removes an entry there;
- root's bind mount of a folder on itself is made after the plan and before the act starts, never during
  the act.

**Harm.** `--permanent` that removes the wrong entry loses a file the user never chose. A move that takes a
mounted volume into the Trash leaves the volume's files to whoever empties the Trash next. A move that puts
another of the user's entries in the Trash, and says the item went, leaves the user looking for it.

**Why tests miss it.** Every bad outcome needs another program to rename, mount or unmount in the instant
between two of clean's system calls. The tests reach a few of those instants through test hooks
(`hook::step` in unlink.rs, `before` in macos/trash.rs). TLC tries every instant, and every sequence of the
other program's steps, within the configs' bounds.

## Does the change touch the verified code?

Last confirmed against: the commit `P5-CORE-28B: …` squash-merges as, 2027-01-02: the files below were read,
and the model ran, on that package's branch, with the changes of P5-WALK-20, P5-WALK-21 and P5-REPO-02B under
it. The first two change what a walk reads of the mounts it meets, and clean refuses an item for any mount in
it; the third changes when a debug build guards the Trash. None of them changes a step of the model. The model
reads the plan at one boundary: for each item, the device and inode it saw, its kind, and whether it refused
it (a link, a mount point, a mount met by its walk, a mount the table lists, a folder with more than one hard
link met by its walk, the home or the index directory, as the item or met by its walk). A change to how the
plan prices its items (the rows it holds, what it reads of the scan, the bytes) leaves that boundary as it is.
A change to these files that merged before that commit and is not one of those
is not covered, nor is one after it: read its diff. Run, with
`base=$(git log -1 --format=%h --grep='^P5-CORE-28B: ' origin/main)`:

    git diff --stat "$base" -- crates/duscope-core/src/clean.rs crates/duscope-core/src/live.rs \
        crates/duscope-walk/src/platform/posix/unlink.rs crates/duscope-walk/src/platform/posix/mod.rs \
        crates/duscope-walk/src/platform/linux/trash.rs crates/duscope-walk/src/platform/macos/trash.rs \
        crates/duscope-walk/src/platform/linux/mounts.rs crates/duscope-walk/src/platform/macos/volume.rs \
        crates/duscope-walk/src/platform/macos/ffi.rs crates/duscope-walk/src/platform/macos/nofollow.rs \
        crates/duscope-walk/src/platform/macos/ident.rs crates/duscope-walk/src/platform/mod.rs crates/duscope-walk/src/lib.rs duscope/src/verbs/clean.rs \
        crates/duscope-mcp/src/tools/delete.rs

If it lists nothing, the model still describes the code; stop here. If it lists a file, read the diff of the
functions in the table below. The change touches the model if it does any of these:
- adds, removes, splits, merges or reorders a system call between the plan and the act on an item: an
  `open`/`openat`, a `stat`/`statx`/`fstatat`, a rename, an `unlinkat`, a read of the mount table or of a
  descriptor's path;
- changes what a check compares (device and inode, kind, the mount-root flag, mount ids, the device of a
  folder, a folder's link count) or what it does when the comparison fails;
- drops or adds `O_NOFOLLOW` (unlink.rs's `ON_THE_WAY`, posix/mod.rs's `OPEN_DIR`), `RENAME_NOREPLACE`, the
  fallback's `lstat`, the move back, or the look after the move;
- changes which refusals the plan makes (`refusal` and the `Kept` it is given, `judged`, `walked_by`'s
  `mount`, `holds` and `linked`) or when `no_mount_in` runs.

Changes elsewhere in those files leave the model alone: the rows and figures of the plan, `--expect-bytes`,
the messages and hints, the `.trashinfo` contents, iCloud's and the volume's refusals on macOS, the index;
and in posix/mod.rs, live.rs, ffi.rs, nofollow.rs and ident.rs, everything but the calls the table names.

| Model (Clean.tla) | Code at that commit |
|---|---|
| `P_read` | clean.rs `made` (the plan, within `planned`, which then asks the index whether a read of it failed: no call on the item), `read_item` (`read_entry`, through live.rs `stat_in_dir`; `CheckedDir::mount_point`; `entry_key`, which reads the item's name again through `CheckedDir::lookup` and its folder through `CheckedDir::ident`, only to tell two items apart in `overlap`), `refusal` (a link, then a mount point; the home and the index directory, `Kept`, which the model's tree does not hold: "Scope"); in the second round `rechecked` (the path's `live::stat`, then the plan made again, each compared with `shown.idents`; the act keeps the answered plan's device and inode, as `rechecked` starts from a clone of `shown` and `clean_execute_until` acts on its `idents`) |
| `P_table` | clean.rs `read_item`'s `holds_mount` (`CheckedDir::mount_point_under`), `refusal`'s arm for it |
| `P_walk` | clean.rs `hold` and `hold_as` (live.rs `hold_in`, then the held folder's device and inode compared with the plan's), `walk_options` (`one_file_system`), `walked_by`'s `Skipped` arm (`mount`, which a later link of a folder, `Skip::LaterLink`, does not set), `judged` (a mount met refuses the item for the Trash; the home, an index directory or a folder on the way to one met, `walked_by`'s `holds`, which compares the device and inode the walk read of each folder with `Kept` and makes no call of its own, refuses it by either method, `home` or `index_dir`; so does a folder with more than one hard link, its `linked`, `hard_linked_folder`; the model's tree holds neither: "Scope") |
| `WayOpen` (in `N_open`, `L_open`, `M_open`, `D_open`) | unlink.rs `CheckedDir::open` and `open_with_top`, both through `CheckedDir::walk`, which opens each directory with `ON_THE_WAY` (one for Linux, one for macOS) through posix/mod.rs `open_with` |
| `N_open`, `N_stat`, `N_path`, `N_table` | clean.rs `trash` (a folder's `no_mount_in`, before `move_to_trash`), `no_mount_in`: `CheckedDir::open`, `holding.stat(name)`, `holding.mount_point_under(name)` (unlink.rs `CheckedDir::mount_point_under`): `fd_path` (linux/mounts.rs, macos/volume.rs), then the table (`mount_point_under`, in the same two files) |
| `L_open`, `L_check` | linux/trash.rs `trash_to`: `CheckedDir::open_with_top`, then `unlink::check_entry` (unlink.rs) |
| `L_rc_check`, `L_rename` | linux/trash.rs `move_to`: its call of `rename_checked`, and the next name on `RenameError::Taken`; unlink.rs `rename_checked`: `checked`, then `rename_noreplace` (`renameat2_noreplace`) and the arms for its `EEXIST` and `ENOENT` |
| `L_fb_lstat`, `L_fb_rename` | unlink.rs `rename_noreplace`'s fallback, where `renameat2` answers `EINVAL`, `ENOSYS` or `EOPNOTSUPP`: `lstat_at` of the new name (posix/mod.rs), then `renameat` |
| `L_after` | unlink.rs `rename_checked`'s `stat_after_move` |
| `L_back`, `L_back_lstat`, `L_back_rename` | unlink.rs `rename_checked`'s move back, `rename_noreplace(to, from)`, with the same fallback; linux/trash.rs `move_to`'s arms for `RenameError::Stranded` and `RenameError::Unread` |
| `M_open`, `M_ident`, `M_entry` | macos/trash.rs `trash` (`CheckedDir::open`), then `move_held`: `dir_by_id` (with nofollow.rs `nofollow_prefix`), `ident(&url)` (an `lstat` of the `/.vol` path), `entry_id` (ffi.rs `getattrlistat`, then the inode compared with the plan's) |
| `M_resolve`, `M_move` | macos/trash.rs `trash_item`, from `move_held`: `NSFileManager`'s rename of `/.vol/<dev>/<ino>/<name>`, inside which the system turns the folder's id into its path and looks that path up again |
| `M_check` | macos/trash.rs `move_held`'s `shown` (the planned entry's path now, by its id: ffi.rs `path_by_id`; else `ident(&moved)`), and the failure `move_held` ends with where it is not shown |
| `D_open`, `D_check` | clean.rs `delete` (`CheckedDir::open` of the item's folder); unlink.rs `unlink_checked` (`checked`, then the kind) or `remove_dir_checked` (`checked`, the kind, then `not_crossed` for a mount's root or another device) |
| `D_unlink` | unlink.rs `unlink_checked`'s `remove_at(parent, name, 0)` |
| `D_open_b` | unlink.rs `remove_dir_checked`: `open_child` (with posix/mod.rs `OPEN_DIR`), `stat_fd` and the compare with the plan's device and inode, `one_link` (on macOS a read of the folder's link count through its descriptor, macos/ident.rs `folder_links`; a folder with more than one is refused, and the model's tree holds none: "Scope"), `MountCheck::check` where statx did not say (on Linux the two descriptors' mount ids; on macOS nothing more) |
| `E_list`, `E_next`, `E_stat`, `E_open`, `E_unlink`, `E_up` | unlink.rs `empty`: `list` of the item and of each folder it opens (posix/mod.rs `list_names`), the level's next name, `stat_at` (on macOS posix/mod.rs `lstat_at`), the mount and device check (else `not_crossed`), `open_with` (posix/mod.rs, with `OPEN_DIR`), `stat_fd` and the compare with what `stat_at` read, `one_link` (as in `D_open_b`), `MountCheck::check`, `remove_at`, and the emptied level's `remove_at` with `AT_REMOVEDIR` |
| `D_rmdir` | unlink.rs `remove_dir_checked`'s `remove_at(parent, name, AT_REMOVEDIR)` |
| `Adv` (`A_step`) | the other program: one `rename`, `renameat2(RENAME_EXCHANGE)`, `unlink`/`rmdir`, `mount` (FUSE, `hdiutil attach -mountpoint`), root's bind `mount`, `umount`, or a new entry that takes the item's inode number |

Each label of `clean` is one system call (or one read of the mount table), with what the code then decides
from the answer, which no other process sees. The other program takes one step at a time, between any two of
clean's. Keep it that way when you edit the model (see "A real bug or a modelling error?"). The plan's labels
are coarser: `P_read` reads the folder and the item, `P_walk` holds the item and walks it, each as one step.
The act checks everything the plan decided again, so a finer plan adds interleavings whose outcomes the act
sees anyway.

## Run it

    skill=.claude/skills/verify-clean-plan
    "$skill"/check.sh                       # the thirteen safety configs, 13 to 23 min
    "$skill"/check.sh fast                  # one config
    "$skill"/check.sh wide permanent-wide   # wide ones, 4 to 13 min each
    "$skill"/check.sh --limits              # each stated window must show, about 1 min
    "$skill"/check.sh --mutants             # after any edit of Clean.tla, 7 to 14 min

Run the safety configs and `--limits` on every change that touches the model, and the six wide configs
before a merge that changes the act's system calls.

The script needs a JDK (11 or later; `java` on `PATH`) and `tla2tools.jar` 1.7.4. When the jar is missing, it
prints the command that fetches it into `~/.cache/duscope-formal/`, and it checks the jar's sha256 on every run.
It copies the model to a temporary directory, translates the PlusCal there, and runs TLC on each config with
4 workers (`DUSCOPE_TLC_WORKERS`, a number or `auto` for one per core, changes that). The repository is left
unchanged. Exit 0 means every config passed: a config TLC ends without saying it found no error is a failure.

In every config the tree is the same: the item `/a/b` (a folder item holds a file `c` and a folder `d`),
another of the user's entries `/v/b` of the same name, the Trash's files folder `/t` (held open, as the code
holds it) with an entry `b` already there, the other program's folder `/s` (holding a symbolic link to `/a`,
one to `/v`, and a folder with a file `b` in it), and a volume of the other program's that it may mount.
Every config checks all eight properties.

| Config | Platform, method, item | The other program may | Steps | States | Time |
|---|---|---|---|---|---|
| `fast` | Linux, Trash, folder; plan made again after a yes | write `/`, the item's folder; reuse the item's inode number | 4 | 2,712,084 | 55 s |
| `unlisted` | Linux, Trash, folder with a volume the mount table does not list | write `/`, the item's folder | 4 | 409,104 | 14 s |
| `mounts` | Linux, Trash, folder | write inside the item; mount its volume there | 6 | 905,961 | 36 s |
| `mounts-renamed` | Linux, Trash, folder | write `/`, the item's folder; mount its volume inside the item | 4 | 3,019,102 | 1 min 19 s to 2 min 13 s |
| `permanent` | Linux 5.8+, `--permanent`, folder | write `/` and inside the item; mount on the item or inside it; root bind-mounts | 3 | 1,859,576 | 24 s |
| `permanent-old` | Linux before 5.8 (no mount-root flag), as `permanent` | as `permanent` | 3 | 1,866,624 | 24 s |
| `permanent-name` | Linux 5.8+, `--permanent`, folder | write `/`, the item's folder; mount its volume inside the item | 4 | 2,631,289 | 1 min 41 s to 3 min 25 s |
| `permanent-file` | Linux, `--permanent`, file | write `/` (the way to the item's folder) | 5 | 193,285 | 11 s |
| `fallback` | Linux without `RENAME_NOREPLACE`, Trash, file | write the item's folder; add entries to the Trash | 5 | 922,007 | 24 s |
| `file` | Linux, Trash, file | write `/`, the item's folder; reuse the item's inode number | 4 | 3,661,479 | 47 s |
| `macos` | macOS before 15.2 (a link followed inside the move), Trash, file | write `/`, the item's folder | 4 | 4,021,892 | 53 s |
| `macos-dir` | macOS, Trash, folder | write inside the item; mount its volume there | 6 | 861,691 | 44 s |
| `macos-permanent` | macOS, `--permanent`, folder | write `/` and inside the item; mount on the item or inside it | 3 | 1,800,248 | 23 s |
| `wide` | as `fast` | as `fast` | 5 | 12,401,576 | 4 min 14 s |
| `permanent-wide` | as `permanent` | as `permanent` | 4 | 21,144,734 | 4 min 20 s |
| `permanent-old-wide` | as `permanent-old` | as `permanent-old` | 4 | 21,245,096 | 4 min 21 s |
| `file-wide` | as `file` | as `file` | 5 | 18,876,788 | 4 min 37 s |
| `macos-wide` | as `macos` | as `macos` | 5 | 22,724,342 | 5 min 59 s |
| `macos-permanent-wide` | as `macos-permanent` | as `macos-permanent` | 4 | 20,167,935 | 4 min 6 s |

Times are from one run with 4 workers (check.sh's default) on an Apple-silicon Mac with 18 cores, with
other work running (load average 4 to 15), before the model had `MovesOnlyCompared`, `mounts-renamed` and
`permanent-name`: the other eleven safety configs took 5 min 56 s together. Those two configs' times are from
three runs with 4 workers on a shared Linux virtual machine, where all thirteen took 13 to 23 min. On the Mac,
the eleven and the wide ones took up to 2.2 times as long with it busier (load average 28 to 55): the safety
configs 8 min 51 s, the wide ones 5 min 56 s to 13 min 6 s each. "Steps" is the other program's budget: the most
system calls it makes in one run.

## Read the result

`PASS fast (… distinct states, … s)`: TLC tried every order of clean's steps and the other program's in that
config, and no property failed.

`FAIL`: the script stops at the first failing config and prints:
- TLC's error, for example `Invariant OnlyPlanned is violated`;
- the trace, one line per step (by `trace.awk`): who moved (`clean` or `other`), the label it ran, and what the
  step changed: entries added (`+A/b=B`: folder `A`'s entry `b` is now object `B`) and taken away, the mounts,
  and clean's answer (`outcome`) and record (`removed`, `trashed`, `mountsMoved`);
- clean's answer and label at the end.

It also saves TLC's whole output under `$TMPDIR` (`duscope-tlc-<config>.out`), every variable at every step.
A failure with no trace is an error in the model itself; the script prints TLC's message.
Read every TLC result with the pstack **`/statechart`** skill:
- for a violation, it tells the shortest path to it in plain words;
- for a pass, it draws a chart of how clean and the other program move between states.

Only the user can start `/statechart`; an agent cannot invoke it. Ask the user to run it on the saved
output, and meanwhile read the one-line-per-step trace yourself.

Objects are named by letters: `R` is `/`, `A` the item's folder, `B` the item, `C` and `D` the file and folder
in it, `V` and `X` the user's other folder and entry, `T` the Trash's files folder and `Old` the entry already
there, `S`, `E`, `F`, `La`, `Ld` the other program's, `MR` and `MF` its volume's root and file, `RB` a new entry
with the item's inode number. Use the table above to turn a label into the code's words, for example: "the
other program renamed `/a/b` away after `holding.stat(name)` and before the mount table was read".

The properties are at the end of `Clean.tla`:

| Property | Says |
|---|---|
| `OnlyPlanned` | what clean removes at the item's name, and leaves in the Trash, has the plan's device and inode (excused: an answer that says to look in the Trash, and what took the name after `--permanent`'s check) |
| `MovesOnlyCompared` | what clean moves to the Trash, even to move it back, has the plan's device and inode, or took the item's name after clean's last compare before the move; no answer excuses it |
| `RemovesOnlyInside` | nothing of the user's outside the item, of the Trash or of a volume is removed; a move to the Trash removes nothing (the fallback's stated window excused) |
| `NeverAcross` | `--permanent` removes nothing in a folder it reached through a mount |
| `NoLinkFollowed` | the act reaches the item's folder without following a link |
| `NoMountTrashed` | no mounted volume goes to the Trash, but one mounted after the act read the mount table, or one that read missed because a folder on the item's path was renamed during it |
| `LeftWhereItIs` | an item refused, gone or replaced is neither removed nor in the Trash |
| `TypeOK` | the model's own sanity |

## A real bug or a modelling error?

A trace is a real bug when every step in it is a step the code and the kernel can take, in that order. Each
label of clean must be one system call of the code (or the one read of the mount table, or of a descriptor's
path); each step of the other program one system call another process may make with the permissions its
config gives. It is a modelling error when the trace depends on one of these:
- a label that does two system calls the code makes separately, or one call split in two;
- a step of the other program that the kernel refuses: renaming a mount point (`EBUSY`), moving a folder to
  another folder without write permission on it (its `..` changes), writing a folder it has no permission on;
- a tree the code cannot meet, or an order the model allows and the code forbids, or the reverse.

Fix a modelling error in the model and say what was wrong. Never weaken a property, shrink a budget or drop
a config to make a real bug pass. Report it, with the trace told in the code's words, and leave the product
code as it is unless the user asks for a fix.

## When the change is meant to change clean

1. Mirror the change in `Clean.tla`, as one label per system call, with a comment that names the code.
2. Run `check.sh --write-translation`, then `check.sh` and `check.sh --limits`. Read any failure as above.
3. Run `check.sh --mutants`. Every mutant must be `killed`.
   - A `STALE` mutant no longer applies to the new model. Remake its patch so that it still makes the code
     change its header describes: `diff -u --label Clean.tla --label Clean.tla Clean.tla <mutated copy>`,
     under the same header lines. Edit only the PlusCal; check.sh translates the mutated copy itself.
   - A `WRONG` mutant failed, but on another property than its header expects. Read its trace. If the
     failure is real, rewrite the header to tell what TLC finds. Every property must keep at least one
     mutant that fails it.
   - A `SURVIVED` mutant means the model no longer catches that code change. Find out why before going on.
4. A new check in the code gets a mutant that drops it, and the mutant must fail. If no config can make it
   fail, say why under "Mutants" (the list of checks without one) or add the config that can.
5. Update the table above: labels and functions, each statement in words, never a line number
   (duscope/tests/skills.rs fails on one).
6. Move "Last confirmed against" to the commit you checked. Do this only after you have confirmed that the
   model describes the code at that commit, never just because `check.sh` passed.

A change that closes a stated window (for example, a fallback that no longer renames over an entry) makes
its `limits/` config pass: `check.sh --limits` then says `MISSING`. Delete that config and its excuse in the
properties (`Reported`, `Excused`, `OnlyPlanned`'s `TookName`, a mount's `late` or `missed`), and change
docs/limits.md or SECURITY.md in the same pull request.

## Mutants: each check is seen to fail

`check.sh --mutants` applies each patch in `mutants/` to a copy of the model and expects the failure its header
names:

| Mutant | The code change it stands for | Config | Caught by |
|---|---|---|---|
| `walk-holds-other` | the plan's walk holds whatever folder is at the item's path, not only the plan's entry (`hold_as`) | `unlisted` | `NoMountTrashed` |
| `walk-misses-mount` | the plan's walk no longer refuses an item it meets a mount in (`walked_by`, `judged`) | `unlisted` | `NoMountTrashed` |
| `no-mount-read` | `trash` no longer calls `no_mount_in`: the mount table is not read again before a folder moves | `mounts` | `NoMountTrashed` |
| `mount-read-name-unchecked` | `no_mount_in` no longer compares what its folder holds at the item's name with the plan's entry (`holding.stat`) | `mounts-renamed` | `NoMountTrashed` |
| `mount-read-after-move` | `trash` reads the mount table after the move, not before: the folder is in the Trash and the answer is `path_changed` | `fast` | `LeftWhereItIs` |
| `way-follows-link` | `CheckedDir`'s walk from `/` follows a symbolic link | `fast` | `NoLinkFollowed` |
| `rename-over` | the move into the Trash is a plain `renameat`, not `RENAME_NOREPLACE` | `fast` | `RemovesOnlyInside` |
| `fallback-no-lstat` | the fallback renames without looking for the name first | `fallback` | `RemovesOnlyInside` |
| `rename-check-unchecked` | `rename_checked` no longer compares what `checked()` reads at the item's name, just before the rename, with the plan's entry | `file` | `MovesOnlyCompared` |
| `after-move-unchecked` | `rename_checked` no longer reads what it moved (`stat_after_move`) | `fast` | `OnlyPlanned` |
| `move-back-over` | the move back renames over what is at the item's name now | `fast` | `RemovesOnlyInside` |
| `move-back-fallback-no-lstat` | the fallback, on the way back, renames without looking for the item's name first | `fallback` | `RemovesOnlyInside` |
| `macos-entry-unchecked` | `entry_id` no longer compares the inode it reads with the plan's | `macos` | `OnlyPlanned` |
| `macos-checks-unchecked` | `move_held` compares neither `ident(&url)` nor `entry_id`'s inode with the plan's entry, and looks for the plan's entry after the move | `macos` | `MovesOnlyCompared` |
| `macos-unchecked` | `move_held` no longer looks for the planned entry where the move put what it moved | `macos` | `OnlyPlanned` |
| `ident-unchecked` | `checked()` no longer compares device and inode with the plan's | `permanent-file` | `OnlyPlanned` |
| `permanent-mount-root` | `remove_dir_checked`'s mount check needs a mount's root *and* another device (`\|\|` made `&&`) | `permanent` | `NeverAcross` |
| `item-open-compare-dropped` | `remove_dir_checked` no longer compares the folder it opened at the item's name with what `checked()` read | `permanent` | `RemovesOnlyInside` (or `NeverAcross`) |
| `item-mount-ids-unchecked` | `remove_dir_checked` no longer asks `MountCheck` where statx does not flag a mount's root | `permanent-old` | `NeverAcross` |
| `inside-mount-root` | the same as `permanent-mount-root` in `empty` | `permanent` | `NeverAcross` |
| `inside-dev-unchecked` | `empty` no longer compares a folder's device with its parent's, the only check there on macOS | `macos-permanent` | `RemovesOnlyInside` (or `NeverAcross`) |
| `open-compare-dropped` | `empty` no longer compares the folder it opened with what it just read | `permanent` | `RemovesOnlyInside` (or `NeverAcross`) |
| `mount-ids-unchecked` | `empty` no longer asks `MountCheck` where statx does not flag a mount's root | `permanent-old` | `NeverAcross` |

Every property but `TypeOK` is failed by at least one mutant. Where a mutant can break two properties, its
`# expect:` names both: TLC reports the one it reaches first.

Every check of clean's in the model has a mutant above that drops it and fails, but these, which decide
nothing the properties can see within the configs (each was dropped in a scratch copy of the model, and the
configs named still passed):
- `P_read`'s refusal of a link or a mount point at the item: the other program starts after that first
  look, and the second round compares device and inode first. Dropped, `fast` and `permanent` reach the same
  states.
- The second round's compare (`rechecked`): the act compares with the answered plan's device and inode
  anyway, as the plan made again keeps them. Dropped, `fast` passes.
- `P_table`, the plan's read of the mount table: the plan's walk meets every mount the table lists. Dropped,
  `fast`, `unlisted`, `mounts` and `macos-dir` reach the same states.
- `L_check`, `trash_to`'s `check_entry` before the Trash's rename: `rename_checked` compares the same name
  again just before it renames, and that compare's mutant fails (`rename-check-unchecked`). Dropped alone,
  `fast` and `file` pass; dropped with that one, `file` fails `MovesOnlyCompared`. What it saves is the
  `.trashinfo` made for an entry that is not the planned one, which the model leaves out.
- `M_ident`, `ident(&url)`'s compare on macOS: `entry_id` reads the inode again in the call that reads the id,
  and its mutants fail. Dropped alone, `macos` passes; dropped with `entry_id`'s, it fails
  (`macos-checks-unchecked`).
- `D_check`'s kind compare: an entry with the plan's device and inode has the plan's kind. Dropped,
  `permanent` and `permanent-file` reach the same states.
- `D_check`'s device compare alone (`remove_dir_checked`'s `stat.dev` with its folder's; `permanent-mount-root`
  covers the `||` as a whole): the compare of device and inode just before it refuses every entry it would.
  Dropped, `permanent` and `macos-permanent` reach the same states.
- `one_link`, `--permanent`'s read of a folder's link count on macOS: no step of the model, whose tree holds no
  folder with two links ("Scope").
- `O_NOFOLLOW` in posix/mod.rs's `OPEN_DIR`, with which `open_child` and `empty` open a folder: a followed
  link fails the open-time compares. With both opens following a final link, `permanent`, `permanent-old` and
  `macos-permanent` pass. With the compares dropped as well, on `permanent` with no mounts (so that only a
  link can matter), a link swapped in for a folder under the item between `stat_at` and the open leads
  `empty` into `/v`, and `RemovesOnlyInside` fails.

Each patch starts with `# config:` (the config it runs), `# expect:` (a regular expression for TLC's error
line) and, if needed, `# tlc:` (extra TLC flags).

## The stated windows: `limits/`

Each config in `limits/` turns off the excuse for one window the documents state (`StatedLimits = FALSE`)
and checks the one property that window breaks. `mount-missed` has a property of its own, `NoMountMissed`:
`NoMountTrashed` but for the window `mount-late` shows, which is the shorter trace wherever both can be. `check.sh --limits` expects each to fail: TLC finding the
window shows the model reaches it, and that the properties excuse it for that reason only. It prints each
window's trace under its line.

| Config | The window | Breaks |
|---|---|---|
| `stranded` | Linux: what took the item's name is moved to the Trash, and another entry takes the name before the move back: "could not be moved back" | `OnlyPlanned` |
| `fallback-replaces` | Linux without `RENAME_NOREPLACE`: an entry made under the name between `lstat` and `renameat` is replaced | `RemovesOnlyInside` |
| `mount-late` | Linux: a volume mounted in the folder after the mount table was read goes to the Trash with it | `NoMountTrashed` |
| `mount-missed` | Linux: a volume mounted in the folder before the mount table was read goes to the Trash with it, when a folder on the item's path was renamed during the read | `NoMountMissed` |
| `permanent-taken` | `--permanent`: what took the item's name after the check is removed by that name | `OnlyPlanned` |
| `macos-name` | macOS: the item's name taken just before the move | `OnlyPlanned` |
| `macos-folder` | macOS: a folder on the way replaced by another folder inside the move | `OnlyPlanned` |
| `macos-link` | macOS before 15.2: a folder on the way replaced by a symbolic link inside the move | `OnlyPlanned` |
| `macos-mount-late` | macOS: as `mount-late` | `NoMountTrashed` |

## Scope: what a pass means

A pass covers the model within the configs' bounds: the one tree above, one item, the other program's budget
of 3 to 6 system calls, and the folders each config lets it write. A bug that needs more steps, a deeper
tree, a second item or other permissions is outside it. So is a combination no config makes. Only on Linux,
in `mounts-renamed` and `permanent-name`, does the other program write the item's folder, or `/`, and also
mount a volume inside the item: no config makes that combination on macOS, on Linux before 5.8, or where the
filesystem has no `RENAME_NOREPLACE`. In `permanent-name` it mounts nothing on the item itself, and root
bind-mounts nothing. `permanent-file` lets it mount nothing: its item is a file, and the volume's root is a
folder. It assumes the following:
- **The other program starts after the plan's first look at the item.** What it does before only changes
  which entry the plan sees; the configs that let it write the item's folder cover an item whose folder is
  its own.
- **Each config's reach.** The other program writes only the folders its config names, its own (`/s` and
  what is in it) and, where named, `/` (the way to the item's folder) or the item's folder or the inside of
  the item. The way to the item here is one folder long, so `/` and the item's folder are every folder on the
  item's path. On a longer path, a program that may write in any folder of it can rename the next one: for the
  read of the mount table by that path (`N_path`, `N_table`) that is the same step, and docs/limits.md says
  "any folder". A folder moved to another folder needs write permission on itself, as the kernel asks. It adds
  entries to the Trash only in `fallback`, and never moves or removes the entries there. It mounts only its
  own volume, on a folder its config names (FUSE on Linux, `hdiutil attach -mountpoint` on macOS). Root's
  bind mount of a folder on itself is given only between the plan and the act: root is outside what
  SECURITY.md protects against, and the configs keep it to the case the mount checks are for, a bind mount
  already there when the act begins.
- **The kernel.** A rename is atomic; `RENAME_NOREPLACE` and `RENAME_EXCHANGE` do what their manual pages
  say; a mount point cannot be renamed (`EBUSY`); a lookup crosses a mount point to the mounted root; `statx`
  flags a mount's root (Linux 5.8 and later); `name_to_handle_at` gives each descriptor's mount id. The
  kernel's own rename semantics are not verified.
- **The Trash.** The home Trash's `files` folder is held open on the item's volume, as `Dirs::open` holds it;
  its `.trashinfo` files, a volume's own Trash (`to_volume`) and the home Trash reached by path are left out.
  On macOS the Trash (`.Trashes`) stays what it is, so the third moment of docs/limits.md (the Trash replaced
  just after the move) is not modelled.
- **The plan.** `P_read` and `P_walk` are one step each. The walk is one look at the held folder: a mount
  under it is met or not. The model's `P_walk` always walks; in the code a folder the plan cannot open to
  walk (one this process may not read) is not walked, and the mount table, read by the plan and again by
  `no_mount_in`, speaks alone for what is mounted in it. `rechecked` runs the same steps again. The plan's
  refusals here are those it reads now; those it takes from the saved scan, for an entry the scan holds, are
  left out with the index.
- **The home and the index directory.** The tree holds neither, so the plan's refusal of an item that is one,
  holds one or lies in the index directory never decides here: `refusal`'s, of the item itself and of the
  folders above it, and `judged`'s, of what the plan's walk met under it (`walked_by`'s `holds`). Both compare
  with `Kept`, which reads the way to each of those folders once a plan (`Way`), before any item's walk. They
  refuse a whole item before anything acts, so they take interleavings away and add none.
- **Folders with more than one hard link** (HFS+, macOS). The tree holds none, and the other program makes
  none. So two refusals never decide here: the plan's, of an item that is or holds one (`judged`'s
  `hard_linked_folder`, from `walked_by`'s `linked`), and `--permanent`'s, of a folder whose link count, read
  from its descriptor before it is emptied, is above one (`one_link`). Each only keeps more in place, so they
  take interleavings away and add none. The window docs/limits.md states for what is left (a link made after
  the folder's count was read, while it is being emptied) is outside the model; a test on a disk image shows
  the refusal (`platform::macos::tests`, `just platform-tests`).
- **Device and inode.** The property compares (device, inode), as the code and docs/limits.md do: an entry
  given the item's inode number after the item was removed has the plan's identity, and moving or removing it
  passes. On a filesystem whose inode numbers are not stable this is not the same entry.
- **macOS.** The model reads `ident(&url)` and `entry_id` through the held folder, and a failed read stops
  the act. In the code `ident(&url)` looks up the `/.vol` path, as the move does (the folder's id to its
  path, then that path looked up again), and `entry_id` answers the plan's inode when its read fails, so the
  act goes on. Modelled the code's way, `macos` and `macos-dir` still pass: the check after the move judges
  by the entry's id.

Left out entirely: NFS, 9p and FUSE semantics beyond the missing `RENAME_NOREPLACE`; FSEvents; the index
and `--from` handles; the MCP approval; iCloud's refusals; the bytes `clean` reports; a second item, and so
`overlap`, which fails a plan that names one entry twice, by any path (`entry_key`); the mount table's
fallback in `MountCheck` (where mount ids cannot be read).

## Last result

2027-01-02, on P5-CORE-28B's branch, with TLC 1.7.4 and 4 workers on a shared Linux x86-64 virtual machine: the
thirteen safety configs and the six wide ones passed, each with the state count in the table above; each of the
nine `limits/` configs failed as its header says; each of the 23 mutants was killed. The model now keeps
what clean's last compare read and which mounts a read of the table missed, so 14 of these configs have more
states than in the runs below, whose counts are those the table gave then.

2027-01-01, on P5-CORE-28A's branch, with TLC 1.7.4. On a shared Linux x86-64 virtual machine, with 4 workers:
the eleven safety configs passed, each with the state count in the table above, and each of the seven
`limits/` configs failed as its header says. On an Apple-silicon Mac, with 2 workers: each of the 20 mutants
was killed. The package's refusals of the home and the index directory, and its reads that tell two items
apart, leave the PlusCal as it was ("Scope"), so the six wide configs were not run again on its last commit:
they passed the same day on an earlier one, on the same statements, each with the state count in the table
above. The runs were not timed.

Before it, the same day, on P5-REPO-02's branch: the same safety configs, `limits/` configs and mutants, with
the same results. That change names the code in the model's comments, the mutants' headers and this file; the
PlusCal, its translation and the configs are unchanged.

Before that, the same day, on 766fd3f4, with TLC 1.7.4: the model, configs and mutants of 2026-12-28 with their
comments and cites brought up to date, the PlusCal and its translation unchanged. On a Linux x86-64 virtual
machine, at the commit that did so: the eleven safety configs and the six wide ones passed, each with the state
count in the table above; each of the seven `limits/` configs failed as its header says; each of the 20 mutants
was killed. The same files passed the safety configs, `--limits` and `--mutants` on an Apple-silicon Mac too,
with the code just before 766fd3f4, whose change to the listed files touches no function in the table. That
pass was not timed: the times in this skill are those of 2026-12-28.

2026-12-28, on P5-CORE-33's branch, with TLC 1.7.4 and 4 workers on an Apple-silicon Mac with other work running
(load average 4 to 15):
- the eleven safety configs passed, in 5 min 56 s together, and the six wide ones, in 4 min 6 s to
  5 min 59 s each (the table above);
- each of the seven `limits/` configs failed as its header says (`--limits`, 48 s);
- each of the 20 mutants was killed (`--mutants`, 7 min 12 s).

The same day, on the same model and configs with 19 mutants and the Mac busier (load average 28 to 55):
safety 8 min 51 s, wide 5 min 56 s to 13 min 6 s each, `--limits` 54 s, `--mutants` 13 min 36 s.

A scratch change to the code that dropped `checked()`'s compare of device and inode was flagged by the
diff step (unlink.rs listed, `checked()` in the table), and the mutant that stands for it,
`ident-unchecked`, fails `OnlyPlanned` on `permanent-file`. Its shortest trace: the other program renames
`/a` away and moves its own folder there, and clean removes the file `b` in it and answers `deleted`. One
that dropped `O_NOFOLLOW` from `OPEN_DIR` is flagged too (posix/mod.rs listed); the model with those opens
following a link still passes, as "Mutants" says.
