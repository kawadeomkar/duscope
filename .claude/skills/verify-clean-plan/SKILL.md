---
name: verify-clean-plan
description: Model-check duscope's clean with TLC. It proves, for every interleaving within the configs' bounds of clean's system calls with another program's renames, link swaps, mounts and reused inode numbers, that between the plan and the act clean moves to a Trash or removes at an item's name only the entry with the plan's device and inode; that what --permanent removes under a folder item it reaches through descriptors, never through a link or across a mount; that nothing else, nothing already in the Trash and no mounted volume is removed or moved to the Trash; and that a refused or changed item stays where it is, but for the windows docs/limits.md and SECURITY.md state. Use before merging any change to crates/duscope-core/src/clean.rs (the plan, the re-check, trash, no_mount_in, delete), crates/duscope-walk/src/platform/posix/unlink.rs, platform/linux/trash.rs, platform/macos/trash.rs, or the mount-table reads clean uses (fd_path, mount_point_under).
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
- a volume mounted in a folder item after the act read the mount table goes to the Trash with it
  (docs/limits.md, "Inside a folder, clean checks what it reads").

**Harm.** `--permanent` that removes the wrong entry loses a file the user never chose. A move that takes a
mounted volume into the Trash leaves the volume's files to whoever empties the Trash next. A move that puts
another of the user's entries in the Trash, and says the item went, leaves the user looking for it.

**Why tests miss it.** Every bad outcome needs another program to rename, mount or unmount in the instant
between two of clean's system calls. The tests reach a few of those instants through test hooks
(`hook::step` in unlink.rs, `before` in macos/trash.rs). TLC tries every instant, and every sequence of the
other program's steps, within the configs' bounds.

## Does the change touch the verified code?

Last confirmed against: 319637a4 (2026-12-28). The model reads the plan at one boundary: for each item, the
device and inode it saw, its kind, and whether it refused it (a link, a mount point, a mount met by its walk,
a mount the table lists). A change to how the plan prices its items (the rows it holds, what it reads of the
scan, the bytes) leaves that boundary as it is. One such change to `clean.rs` was in flight when this line
was written, the plan's per-row hold: whichever of it and this skill merged second runs `check.sh` again at
its merge and moves this line there. A change to these files that merged after 319637a4 and before this line
moved is not covered: read its diff too. Run, with `base=319637a4`:

    git diff --stat "$base" -- crates/duscope-core/src/clean.rs \
        crates/duscope-walk/src/platform/posix/unlink.rs crates/duscope-walk/src/platform/linux/trash.rs \
        crates/duscope-walk/src/platform/macos/trash.rs crates/duscope-walk/src/platform/linux/mounts.rs \
        crates/duscope-walk/src/platform/macos/volume.rs crates/duscope-walk/src/platform/mod.rs \
        crates/duscope-walk/src/lib.rs duscope/src/verbs/clean.rs crates/duscope-mcp/src/tools/delete.rs

If it lists nothing, the model still describes the code; stop here. If it lists a file, read the diff of the
functions in the table below. The change touches the model if it does any of these:
- adds, removes, splits, merges or reorders a system call between the plan and the act on an item: an
  `open`/`openat`, a `stat`/`statx`/`fstatat`, a rename, an `unlinkat`, a read of the mount table or of a
  descriptor's path;
- changes what a check compares (device and inode, kind, the mount-root flag, mount ids, the device of a
  folder) or what it does when the comparison fails;
- drops or adds `O_NOFOLLOW`, `RENAME_NOREPLACE`, the fallback's `lstat`, the move back, or the look after
  the move;
- changes which refusals the plan makes (`refusal`, `judged`, `walked_by`'s mount) or when `no_mount_in`
  runs.

Changes elsewhere in those files leave the model alone: the rows and figures of the plan, `--expect-bytes`,
the messages and hints, the `.trashinfo` contents, iCloud's and the volume's refusals on macOS, the index.

| Model (Clean.tla) | Code at 319637a4 |
|---|---|
| `P_read` | clean.rs `read_item` (709-749: `read_entry` 710, `mount_point` 724), `refusal` (1478: a link 1485, a mount point 1505-1506); in the second round `rechecked` (489) |
| `P_table` | clean.rs `read_item`'s `holds_mount` (725-727), `refusal` (1511-1512) |
| `P_walk` | clean.rs `hold` (819) and `hold_as` (792), `walk_options` (1268, `one_file_system`), `walked_by`'s `Skipped` arm (1397-1402), `judged` (885-890) |
| `WayOpen` (in `N_open`, `L_open`, `M_open`, `D_open`) | unlink.rs `CheckedDir::open` (82) / `open_with_top` (100), `walk` (128-173), `ON_THE_WAY` (1184 Linux, 1205 macOS) |
| `N_open`, `N_stat`, `N_path`, `N_table` | clean.rs `trash` (1822-1824), `no_mount_in` (1885): `CheckedDir::open` (1891), `holding.stat(name)` (1892), `mount_point_under` (1893; unlink.rs 409-412): `fd_path` (linux/mounts.rs 500, macos/volume.rs 74), then the table (linux/mounts.rs 518, macos/volume.rs 87) |
| `L_open`, `L_check` | linux/trash.rs `trash_to` (77-78): `open_with_top`, `unlink::check_entry` (unlink.rs 668-675) |
| `L_rc_check`, `L_rename` | linux/trash.rs `move_to` (337; `rename_checked` 378, `Taken` 382); unlink.rs `rename_checked` (745): `checked` (761), `rename_noreplace` (764, 810-813), `EEXIST`/`ENOENT` (766-773) |
| `L_fb_lstat`, `L_fb_rename` | unlink.rs `rename_noreplace`'s fallback: `EINVAL`/`ENOSYS`/`EOPNOTSUPP` (814-819), `lstat_at` (820-821), `renameat` (822-823) |
| `L_after` | unlink.rs `stat_after_move` (780-784, 799) |
| `L_back`, `L_back_lstat`, `L_back_rename` | unlink.rs `rename_checked`'s move back (785-793); linux/trash.rs `Stranded`/`Unread` (391-420) |
| `M_open`, `M_ident`, `M_entry` | macos/trash.rs `trash` (66), `move_held` (124): `dir_by_id` (134), `ident(&url)` (170), `entry_id` (207, 709) |
| `M_resolve`, `M_move` | macos/trash.rs `trash_item` (216, 767): `NSFileManager`'s rename of `/.vol/<dev>/<ino>/<name>`, inside which the system turns the folder's id into its path and looks that path up again |
| `M_check` | macos/trash.rs `move_held`'s `shown` (227-230) and its failure (231-237) |
| `D_open`, `D_check` | clean.rs `delete` (1953-1968); unlink.rs `unlink_checked` (581: `checked` 588, kind 589) or `remove_dir_checked` (621: `checked` 628, kind 629, `not_crossed` 632-634) |
| `D_unlink` | unlink.rs `unlink_checked`'s `remove_at(parent, name, 0)` (594-597) |
| `D_open_b` | unlink.rs `remove_dir_checked`: `open_child` (635), `stat_fd` and the compare (636-642), `MountCheck` where statx did not say (645-649; Linux 1563-1598, macOS 1608) |
| `E_list`, `E_next`, `E_stat`, `E_open`, `E_unlink`, `E_up` | unlink.rs `empty` (1024): `list` (1131, called at 1032 and 1105), the next name (1045), `stat_at` (1069-1077), the mount and device check (1079-1082), `open_with` (1085-1092), the compare (1093-1099), `MountCheck` (1100-1104), `remove_at` (1120-1125), the emptied level's `rmdir` (1047-1061) |
| `D_rmdir` | unlink.rs `remove_dir_checked`'s `remove_at(parent, name, AT_REMOVEDIR)` (651-654) |
| `Adv` (`A_step`) | the other program: one `rename`, `renameat2(RENAME_EXCHANGE)`, `unlink`/`rmdir`, `mount` (FUSE, `hdiutil attach -mountpoint`), root's bind `mount`, `umount`, or a new entry that takes the item's inode number |

Each label of `clean` is one system call (or one read of the mount table), with what the code then decides
from the answer, which no other process sees. The other program takes one step at a time, between any two of
clean's. Keep it that way when you edit the model (see "A real bug or a modelling error?"). The plan's labels
are coarser: `P_read` reads the folder and the item, `P_walk` holds the item and walks it, each as one step.
The act checks everything the plan decided again, so a finer plan adds interleavings whose outcomes the act
sees anyway.

## Run it

    skill=.claude/skills/verify-clean-plan
    "$skill"/check.sh                       # the eleven safety configs, about 4.5 min
    "$skill"/check.sh fast                  # one config
    "$skill"/check.sh wide permanent-wide   # wide ones, minutes each
    "$skill"/check.sh --limits              # each stated window must show, about 15 s
    "$skill"/check.sh --mutants             # after any edit of Clean.tla, about 4.5 min

Run the safety configs and `--limits` on every change that touches the model, and the six wide configs
before a merge that changes the act's system calls.

The script needs a JDK (11 or later; `java` on `PATH`) and `tla2tools.jar` 1.7.4. When the jar is missing, it
prints the command that fetches it into `~/.cache/duscope-formal/`, and it checks the jar's sha256 on every run.
It copies the model to a temporary directory, translates the PlusCal there, and runs TLC on each config. The
repository is left unchanged. Exit 0 means every config passed.

In every config the tree is the same: the item `/a/b` (a folder item holds a file `c` and a folder `d`),
another of the user's entries `/v/b` of the same name, the Trash's files folder `/t` (held open, as the code
holds it) with an entry `b` already there, the other program's folder `/s` (holding a symbolic link to `/a`,
one to `/v`, and a folder with a file `b` in it), and a volume of the other program's that it may mount.
Every config checks all seven properties.

| Config | Platform, method, item | The other program may | Steps | States | Time |
|---|---|---|---|---|---|
| `fast` | Linux, Trash, folder; plan made again after a yes | write `/`, the item's folder; reuse the item's inode number | 4 | 2,525,610 | 41 s |
| `unlisted` | Linux, Trash, folder with a volume the mount table does not list | write `/`, the item's folder | 4 | 409,104 | 8 s |
| `mounts` | Linux, Trash, folder | write inside the item; mount its volume there | 6 | 905,961 | 27 s |
| `permanent` | Linux 5.8+, `--permanent`, folder | write `/` and inside the item; mount there; root bind-mounts | 3 | 1,748,523 | 16 s |
| `permanent-old` | Linux before 5.8 (no mount-root flag), as `permanent` | as `permanent` | 3 | 1,755,432 | 24 s |
| `permanent-file` | Linux, `--permanent`, file | write `/` (the way to the item's folder) | 5 | 182,857 | 6 s |
| `fallback` | Linux without `RENAME_NOREPLACE`, Trash, file | write the item's folder; add entries to the Trash | 5 | 587,047 | 18 s |
| `file` | Linux, Trash, file | write `/`, the item's folder; reuse the item's inode number | 4 | 2,753,172 | 40 s |
| `macos` | macOS before 15.2 (a link followed inside the move), Trash, file | write `/`, the item's folder | 4 | 3,821,602 | 51 s |
| `macos-dir` | macOS, Trash, folder | write inside the item; mount its volume there | 6 | 861,691 | 26 s |
| `macos-permanent` | macOS, `--permanent`, folder | write `/` and inside the item; mount there | 3 | 1,691,171 | 16 s |
| `wide` | as `fast` | as `fast` | 5 | 11,079,570 | 4 min 10 s |
| `permanent-wide` | as `permanent` | as `permanent` | 4 | 19,260,080 | 3 min 53 s |
| `permanent-old-wide` | as `permanent-old` | as `permanent-old` | 4 | 19,356,567 | 4 min 10 s |
| `file-wide` | as `file` | as `file` | 5 | 12,974,057 | 4 min 34 s |
| `macos-wide` | as `macos` | as `macos` | 5 | 21,313,866 | 6 min 26 s |
| `macos-permanent-wide` | as `macos-permanent` | as `macos-permanent` | 4 | 18,340,363 | 3 min 50 s |

Times are from an Apple-silicon Mac with `DUSCOPE_TLC_WORKERS=4` (the default is TLC's `-workers auto`),
under other load. "Steps" is the other program's budget: the most system calls it makes in one run.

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
| `OnlyPlanned` | what clean removes at the item's name, and leaves in the Trash, has the plan's device and inode (an answer that says to look in the Trash excused) |
| `RemovesOnlyInside` | nothing of the user's outside the item, of the Trash or of a volume is removed; a move to the Trash removes nothing (the fallback's stated window excused) |
| `NeverAcross` | `--permanent` removes nothing in a folder it reached through a mount |
| `NoLinkFollowed` | the act reaches the item's folder without following a link |
| `NoMountTrashed` | no mounted volume goes to the Trash, but one mounted after the act read the mount table |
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
4. Update the table above (labels, functions, line numbers).
5. Move "Last confirmed against" to the commit you checked. Do this only after you have confirmed that the
   model describes the code at that commit, never just because `check.sh` passed.

A change that closes a stated window (for example, a fallback that no longer renames over an entry) makes
its `limits/` config pass: `check.sh --limits` then says `MISSING`. Delete that config and its excuse in the
properties (`Reported`, `Excused`, a mount's `late`), and change docs/limits.md or SECURITY.md in the same
pull request.

## Mutants: each check is seen to fail

`check.sh --mutants` applies each patch in `mutants/` to a copy of the model and expects the failure its header
names:

| Mutant | The code change it stands for | Config | Caught by |
|---|---|---|---|
| `no-mount-read` | `trash` no longer calls `no_mount_in`: the mount table is not read again before a folder moves | `mounts` | `NoMountTrashed` |
| `walk-misses-mount` | the plan's walk no longer refuses an item it meets a mount in (`walked_by`, `judged`) | `unlisted` | `NoMountTrashed` |
| `permanent-mount-root` | `remove_dir_checked`'s mount check needs a mount's root *and* another device (`\|\|` made `&&`, unlink.rs:632) | `permanent` | `NeverAcross` |
| `inside-mount-root` | the same in `empty` (unlink.rs:1080) | `permanent` | `NeverAcross` |
| `way-follows-link` | `CheckedDir`'s walk from `/` follows a symbolic link | `fast` | `NoLinkFollowed` |
| `rename-over` | the move into the Trash is a plain `renameat`, not `RENAME_NOREPLACE` | `fast` | `RemovesOnlyInside` |
| `move-back-over` | the move back renames over what is at the item's name now | `fast` | `RemovesOnlyInside` |
| `after-move-unchecked` | `rename_checked` no longer reads what it moved (`stat_after_move`) | `fast` | `OnlyPlanned` |
| `ident-unchecked` | `checked()` no longer compares device and inode with the plan's | `permanent-file` | `OnlyPlanned` |
| `open-compare-dropped` | `empty` no longer compares the folder it opened with what it just read | `permanent` | `RemovesOnlyInside` (or `NeverAcross`) |
| `mount-ids-unchecked` | `empty` no longer asks `MountCheck` where statx does not flag a mount's root | `permanent-old` | `NeverAcross` |
| `fallback-no-lstat` | the fallback renames without looking for the name first | `fallback` | `RemovesOnlyInside` |
| `macos-unchecked` | `move_held` no longer looks for the planned entry where the move put what it moved | `macos` | `OnlyPlanned` |
| `mount-read-after-move` | `trash` reads the mount table after the move, not before: the folder is in the Trash and the answer is `path_changed` | `fast` | `LeftWhereItIs` |

Every property but `TypeOK` is failed by at least one mutant. Where a mutant can break two properties, its
`# expect:` names both: TLC reports the one it reaches first.

Each patch starts with `# config:` (the config it runs), `# expect:` (a regular expression for TLC's error
line) and, if needed, `# tlc:` (extra TLC flags).

## The stated windows: `limits/`

Each config in `limits/` turns off the excuse for one window the documents state (`StatedLimits = FALSE`)
and checks the one property that window breaks. `check.sh --limits` expects each to fail: TLC finding the
window shows the model reaches it, and that the properties excuse it for that reason only.

| Config | The window | Breaks |
|---|---|---|
| `stranded` | Linux: what took the item's name is moved to the Trash, and another entry takes the name before the move back: "could not be moved back" | `OnlyPlanned` |
| `fallback-replaces` | Linux without `RENAME_NOREPLACE`: an entry made under the name between `lstat` and `renameat` is replaced | `RemovesOnlyInside` |
| `mount-late` | Linux: a volume mounted in the folder after the mount table was read goes to the Trash with it | `NoMountTrashed` |
| `macos-name` | macOS: the item's name taken just before the move | `OnlyPlanned` |
| `macos-folder` | macOS: a folder on the way replaced by another folder inside the move | `OnlyPlanned` |
| `macos-link` | macOS before 15.2: a folder on the way replaced by a symbolic link inside the move | `OnlyPlanned` |
| `macos-mount-late` | macOS: as `mount-late` | `NoMountTrashed` |

## Scope: what a pass means

A pass covers the model within the configs' bounds: the one tree above, one item, the other program's budget
of 3 to 6 system calls, and the folders each config lets it write. A bug that needs more steps, a deeper
tree, a second item or other permissions is outside it. So is a combination no config makes: no config
lets the other program write the item's folder, or `/`, and also mount a volume inside the item, and none
lets it write the item's folder under `--permanent`. It assumes the following:
- **The other program starts after the plan's first look at the item.** What it does before only changes
  which entry the plan sees; the configs that let it write the item's folder cover an item whose folder is
  its own.
- **Each config's reach.** The other program writes only the folders its config names, its own (`/s` and
  what is in it) and, where named, `/` (the way to the item's folder) or the item's folder or the inside of
  the item. A folder moved to another folder needs write permission on itself, as the kernel asks. It adds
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
  under it is met or not. `rechecked` runs the same steps again.
- **Device and inode.** The property compares (device, inode), as the code and docs/limits.md do: an entry
  given the item's inode number after the item was removed has the plan's identity, and moving or removing it
  passes. On a filesystem whose inode numbers are not stable this is not the same entry.
- **macOS.** `ident` and `entry_id` read through the held folder; only the move itself turns the folder's id
  into a path and looks it up again.

Left out entirely: NFS, 9p and FUSE semantics beyond the missing `RENAME_NOREPLACE`; FSEvents; the index
and `--from` handles; the MCP approval; iCloud's refusals; the bytes `clean` reports; a second item; the
mount table's fallback in `MountCheck` (where mount ids cannot be read).

## Last result

2026-12-28, at 319637a4, with TLC 1.7.4 and 4 workers on an Apple-silicon Mac:
- the eleven safety configs passed, in 4 min 33 s together, and the six wide ones, in 3 min 50 s to
  6 min 26 s each (the table above);
- each of the seven `limits/` configs failed as its header says (`--limits`, 14 s);
- each of the 14 mutants was killed (`--mutants`, 4 min 16 s).

A scratch change to the code that dropped `checked()`'s compare of device and inode was flagged by the
diff step (unlink.rs listed, `checked()` in the table), and the mutant that stands for it,
`ident-unchecked`, fails `OnlyPlanned` on `permanent-file`. Its shortest trace: the other program renames
`/a` away and moves its own folder there, and clean removes the file `b` in it and answers `deleted`.
