------------------------------- MODULE Clean -------------------------------
(***************************************************************************)
(* duscope's clean, as a PlusCal model for the TLC model checker: the plan *)
(* of one item, /a/b, then the act on it (a move to the Trash, or          *)
(* --permanent), beside another program that between any two of clean's   *)
(* steps may rename, swap a directory for a symbolic link, mount or        *)
(* unmount, and give a new entry the item's inode number.                  *)
(*                                                                         *)
(* Code, at the sync commit SKILL.md records: crates/duscope-core/src/     *)
(* clean.rs (read_item, judged, walked_by, rechecked, trash, no_mount_in,  *)
(* delete); crates/duscope-walk/src/platform/posix/unlink.rs (CheckedDir,  *)
(* unlink_checked, remove_dir_checked, empty, rename_checked,              *)
(* rename_noreplace); platform/linux/trash.rs (trash_to, move_to) and      *)
(* platform/macos/trash.rs (move_held). Each label of clean is one system  *)
(* call of the code, and its comment names the code it stands for.         *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS
    Method,        \* "trash" (the default) or "permanent"
    Platform,      \* "linux" or "macos"
    ItemKind,      \* "dir" or "file": what the plan finds at /a/b
    NoReplace,     \* Linux: renameat2 takes RENAME_NOREPLACE (FALSE: NFS, 9p,
                   \* Ceph, FUSE without it, Linux before 3.15)
    MountRootFlag, \* Linux 5.8 and later: statx flags a mount's root
    Recheck,       \* the plan is made again after a person's yes
    Unlisted,      \* a volume mounted on /a/b/d before the plan that the mount
                   \* table does not list where clean looks for it
    MacFollow,     \* macOS before 15.2: the move's own lookup of the folder's
                   \* path follows a symbolic link
    StatedLimits,  \* the properties allow what docs/limits.md and SECURITY.md state
    Budget,        \* the other program's steps
    AdvWrites,     \* the directories it may write
    AdvAdds,       \* the directories it may only add entries to (by a rename into them)
    AdvMounts,     \* the directories it may mount its volume (MR) on
    Binds,         \* directories root bind-mounts on themselves between the plan and the act
    AdvReuse,      \* it may give a new entry the item's inode number once the item is gone
    Names          \* the names it may use

ASSUME /\ Method \in {"trash", "permanent"}
       /\ Platform \in {"linux", "macos"}
       /\ ItemKind \in {"dir", "file"}
       /\ Platform = "macos" => ~MountRootFlag /\ NoReplace /\ Binds = {}
       /\ Platform = "linux" => ~MacFollow
       /\ Unlisted => ItemKind = "dir"
       /\ Budget \in Nat

(***************************************************************************)
(* The tree. Objects are inodes. A symbolic link is never followed but     *)
(* where MacFollow says; La leads to A, Ld to V, so a link followed on the *)
(* way reaches the item's folder wherever it was moved, or another folder  *)
(* that holds an entry of the item's name.                                 *)
(*                                                                         *)
(*   /a/b      the item B; a directory item holds c (a file C) and d (D)   *)
(*   /v/b      X, another of the user's entries, of the item's name        *)
(*   /t        the Trash's files folder, held open; t/b is Old, an entry   *)
(*             already there                                               *)
(*   /s        the other program's: a (La), b (E, which holds b, F), c (Ld) *)
(*   MR        the root of a volume of its (MF in it), not mounted         *)
(*   RB        an entry it may make with the item's inode number           *)
(***************************************************************************)
None == "none"
Dirs == {"R", "A", "D", "V", "T", "S", "E", "MR"}
Kind(o) == CASE o \in Dirs -> "dir"
             [] o \in {"La", "Ld"} -> "link"
             [] o = "B" -> ItemKind
             [] o = "RB" -> ItemKind
             [] OTHER -> "file"
Target(o) == IF o = "La" THEN "A" ELSE "V"
Dev(o) == IF o \in {"MR", "MF"} THEN 2 ELSE 1
Ident(o) == <<Dev(o), IF o = "RB" THEN "B" ELSE o>>   \* (st_dev, st_ino)
TName == << "b", "b2" >>                              \* the names a move tries in the Trash
\* What clean may never remove, nor leave in a Trash: the user's other
\* entries, the Trash's own, and a mounted volume's.
Protected == {"R", "A", "V", "X", "T", "Old", "MR", "MF"}
RootFd == [obj |-> "R", mnt |-> 1]
TrashFd == [obj |-> "T", mnt |-> 1]
NoFd == [obj |-> None, mnt |-> 0]
NoSlot == <<None, None>>
NoStat == [err |-> "none", obj |-> None, ident |-> None, kind |-> None, dev |-> 0, mount |-> "no"]
ActStart == {"N_open", "L_open", "M_open", "D_open"}
InitLinks ==
    {<<"R", "a", "A">>, <<"R", "v", "V">>, <<"R", "s", "S">>, <<"R", "t", "T">>,
     <<"A", "b", "B">>, <<"V", "b", "X">>, <<"T", "b", "Old">>,
     <<"S", "a", "La">>, <<"S", "b", "E">>, <<"S", "c", "Ld">>, <<"E", "b", "F">>,
     <<"MR", "c", "MF">>}
    \cup (IF ItemKind = "dir" THEN {<<"B", "c", "C">>, <<"B", "d", "D">>} ELSE {})
InitMounts ==
    IF Unlisted THEN {[at |-> "D", root |-> "MR", id |-> 3, listed |-> FALSE,
                       late |-> FALSE, missed |-> FALSE]}
    ELSE {}

(* --algorithm clean

\* Each label of clean is one system call (or one read of the mount table),
\* with what the code decides from its answer, which no other process sees.
\* The other program may take a step between any two of clean's.

variables
    links = InitLinks,      \* each folder's entries: <<folder, name, object>>
    mounts = InitMounts,    \* [at, root, id, listed, late, missed]: root mounted on at
    budget = Budget,        \* the other program's steps left
    plan = [ident |-> None, kind |-> None],  \* what the plan saw at /a/b
    outcome = "running",    \* clean's answer for the item
    readDone = FALSE,       \* the act has read the mount table for the item
    bHeld = FALSE,          \* clean holds the item open: its inode number stays taken
    fbSlot = NoSlot,         \* the fallback's name, between its lstat and its renameat
    fbChanged = FALSE,      \* the other program changed that name in between
    \* What clean did, for the properties.
    seen = None,            \* what its last compare before the move or the removal read at the item's name
    removed = {},           \* objects clean removed (unlinkat, rmdir, renamed over)
    topRemoved = {},        \* those removed at the item's own name
    across = FALSE,         \* clean removed an entry of a folder it reached through a mount
    wayLink = FALSE,        \* clean reached the item's folder through a symbolic link
    trashed = {},           \* objects clean moved into the Trash and did not move back
    mountsMoved = {},       \* mounts under what clean moved into the Trash, at the move
    fbExcused = {},         \* objects the fallback renamed over, made there in between
    cleanDone = FALSE;

define
    EntryOf(p, n) ==
        LET ls == {l \in links : l[1] = p /\ l[2] = n}
        IN IF ls = {} THEN None ELSE (CHOOSE l \in ls : TRUE)[3]
    Linked(o) == \E l \in links : l[3] = o
    Children(S) == {l[3] : l \in {k \in links : k[1] \in S}}
    \* o and everything under it through entries (not through a mount)
    Under(o) == LET d1 == {o} \cup Children({o})
                    d2 == d1 \cup Children(d1)
                    d3 == d2 \cup Children(d2)
                IN d3 \cup Children(d3)
    Covered(o) == \E m \in mounts : m.at = o
    Over(o) == CHOOSE m \in mounts : m.at = o
    \* What a lookup of n in p reaches: past a mount point, the mounted root.
    Look(p, n) == LET o == EntryOf(p, n)
                  IN IF o # None /\ Covered(o) THEN Over(o).root ELSE o
    \* openat(fd, n, O_NOFOLLOW | O_DIRECTORY): a link fails (ELOOP); the
    \* descriptor is on the mount the lookup lands on.
    OpenDir(fd, n) ==
        LET o == Look(fd.obj, n)
            e == EntryOf(fd.obj, n)
        IN IF o = None THEN [err |-> "ENOENT", fd |-> NoFd]
           ELSE IF Kind(o) = "link" THEN [err |-> "ELOOP", fd |-> NoFd]
           ELSE IF Kind(o) # "dir" THEN [err |-> "ENOTDIR", fd |-> NoFd]
           ELSE [err |-> "ok",
                 fd |-> [obj |-> o, mnt |-> IF Covered(e) THEN Over(e).id ELSE fd.mnt]]
    \* CheckedDir's walk from "/" to the item's folder, one name: "a".
    WayOpen == OpenDir(RootFd, "a")
    \* statx(fd, n, AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT), or fstatat: a link
    \* is the link; mount is "unknown" where statx does not flag a mount's root.
    StatAt(fd, n) ==
        LET o == Look(fd.obj, n)
        IN IF o = None THEN [NoStat EXCEPT !.err = "ENOENT"]
           ELSE [err |-> "ok", obj |-> o, ident |-> Ident(o), kind |-> Kind(o),
                 dev |-> Dev(o),
                 mount |-> IF ~MountRootFlag THEN "unknown"
                           ELSE IF Covered(EntryOf(fd.obj, n)) THEN "yes" ELSE "no"]
    \* CheckedDir::mount_point: a directory on another device than its
    \* folder, or a mount's root, as statx or the mount ids tell.
    MountPoint(fd, n, s) == Covered(EntryOf(fd.obj, n)) \/ (s.kind = "dir" /\ s.dev # Dev(fd.obj))
    \* The plan's walk of the held directory o, on its volume only: told of
    \* each mount under o it does not enter, listed or not.
    WalkMeets(o) == \E m \in mounts : m.at \in Under(o) \ {o}
    \* read_item's look at /a/b: "a" opened without following a link, "b" read in it.
    PlanLook == LET r == WayOpen
                IN IF r.err = "ENOENT" THEN [err |-> "notfound", st |-> NoStat, fd |-> NoFd]
                   ELSE IF r.err # "ok" THEN [err |-> "changed", st |-> NoStat, fd |-> NoFd]
                   ELSE LET s == StatAt(r.fd, "b")
                        IN IF s.err # "ok" THEN [err |-> "notfound", st |-> s, fd |-> r.fd]
                           ELSE [err |-> "ok", st |-> s, fd |-> r.fd]
    LinkOnWay == Kind(EntryOf("R", "a")) = "link"
    MoveLink(p, n, q, m) == LET o == EntryOf(p, n)
                            IN (links \ {<<p, n, o>>}) \cup {<<q, m, o>>}
    \* rename(2) without a flag: what is at the new name goes.
    RenameOver(p, n, q, m) == LET o == EntryOf(p, n)
                                  t == EntryOf(q, m)
                              IN (links \ {<<p, n, o>>, <<q, m, t>>}) \cup {<<q, m, o>>}
    CanReplace(o, t) ==
        \/ t = None
        \/ /\ ~Covered(t)
           /\ \/ Kind(o) = "dir" /\ Kind(t) = "dir" /\ Children({t}) = {}
              \/ Kind(o) # "dir" /\ Kind(t) # "dir"
    MountsUnder(o) == {m \in mounts : m.at \in Under(o)}
    \* A directory's path as the system gives it (from its descriptor, or on
    \* macOS from its id), at most four names deep, and on macOS that path
    \* looked up again from "/".
    ParentOf(o) == LET ls == {l \in links : l[3] = o}
                   IN IF ls = {} THEN None ELSE (CHOOSE l \in ls : TRUE)[1]
    NameOf(o) == (CHOOSE l \in links : l[3] = o)[2]
    PathOf(o) ==
        LET p1 == ParentOf(o)
            p2 == IF p1 \in {None, "R"} THEN None ELSE ParentOf(p1)
            p3 == IF p2 \in {None, "R"} THEN None ELSE ParentOf(p2)
            p4 == IF p3 \in {None, "R"} THEN None ELSE ParentOf(p3)
        IN IF o = "R" THEN << >>
           ELSE IF p1 = None THEN None
           ELSE IF p1 = "R" THEN << NameOf(o) >>
           ELSE IF p2 = None THEN None
           ELSE IF p2 = "R" THEN << NameOf(p1), NameOf(o) >>
           ELSE IF p3 = None THEN None
           ELSE IF p3 = "R" THEN << NameOf(p2), NameOf(p1), NameOf(o) >>
           ELSE IF p4 = "R" THEN << NameOf(p3), NameOf(p2), NameOf(p1), NameOf(o) >>
           ELSE None
    \* fd_path (linux/mounts.rs, macos/volume.rs): the path the system
    \* gives for a descriptor's directory now, joined with n.
    FdPath(fd, n) == LET q == PathOf(fd.obj) IN IF q = None THEN None ELSE Append(q, n)
    PrefixOf(q, r) == Len(q) <= Len(r) /\ SubSeq(r, 1, Len(q)) = q
    \* mount_point_under (linux/mounts.rs, macos/volume.rs): the mount
    \* table read now, a mount point it lists at the path q or under it.
    Lists(m, q) == q # None /\ m.listed /\ PathOf(m.at) # None /\ PrefixOf(q, PathOf(m.at))
    TableAt(q) == \E m \in mounts : Lists(m, q)
    Step(d, n, follow) ==
        LET o == IF d = None THEN None ELSE Look(d, n)
        IN IF o = None THEN None
           ELSE IF Kind(o) = "link" THEN (IF follow THEN Target(o) ELSE None)
           ELSE IF Kind(o) = "dir" THEN o ELSE None
    Resolve(path, follow) ==
        LET d1 == IF Len(path) >= 1 THEN Step("R", path[1], follow) ELSE "R"
            d2 == IF Len(path) >= 2 THEN Step(d1, path[2], follow) ELSE d1
        IN IF Len(path) >= 3 THEN Step(d2, path[3], follow) ELSE d2
    FreeName(d) == CHOOSE n \in {"b", "b2"} : EntryOf(d, n) = None
    HasFreeName(d) == EntryOf(d, "b") = None \/ EntryOf(d, "b2") = None
    \* The folders the other program may write now, and add to.
    WDirs == {o \in AdvWrites : (o = "R" \/ Linked(o)) /\ Kind(o) = "dir" /\ ~Covered(o)}
    ADirs == WDirs \cup {o \in AdvAdds : Linked(o) /\ ~Covered(o)}
    \* rename(2) of o from p to q: a directory moved to another folder needs
    \* its own write permission (its ".." changes); a mount point never
    \* moves; nothing moves under itself.
    CanMove(o, p, q) == /\ ~Covered(o)
                        /\ p = q \/ Kind(o) # "dir" \/ o \in AdvWrites
                        /\ q \notin Under(o)
end define;

process Clean = "clean"
variables
    round = 1,     \* 2: the plan made again after the person's yes
    pfd = NoFd,    \* the plan's folder
    fdN = NoFd,    \* no_mount_in's folder
    fdP = NoFd,    \* the act's folder
    st = NoStat,   \* the item, or the entry under it, as last read
    tn = 1,        \* the Trash name tried: TName[tn]
    id = None,     \* macOS: the planned entry, by its own id
    path = << >>,  \* macOS: the folder's path, as the system gives it
    npath = << >>, \* no_mount_in: the item's path, from its folder's descriptor
    moved = None,  \* macOS: what the move took
    levels = << >>, \* empty(): one level per directory open: [fd, names, name]
    cur = None;    \* empty(): the name being removed at the top level
begin
\* ---- The plan (clean_plan_until; clean_recheck_until in the second round) ----
P_read:
    \* read_item (clean.rs): the entry at /a/b, read through its folder
    \* without following a link (read_entry, live.rs stat_in_dir); refusal:
    \* a symbolic link, a mount point (read_item's mount_point). The second
    \* round (rechecked) also wants the answered plan's (dev, ino): the
    \* path's stat, then the plan made again, each against shown.idents.
    \* What refusal takes from the saved scan, for an entry the scan holds,
    \* is left out with the index: the plan here refuses on what it reads now.
    \* read_item also reads what tells the item from another (entry_key), for
    \* overlap: there is one item here. The home and the index directory,
    \* which refusal refuses by either method (Kept), are in no folder of this
    \* tree: their refusals, which only keep more in place, decide nothing.
    with r = PlanLook do
        if r.err # "ok" then
            outcome := IF round = 1 THEN "planfailed" ELSE "changed";
            goto Finish;
        elsif round = 2 /\ r.st.ident # plan.ident then
            outcome := "changed";
            goto Finish;
        elsif r.st.kind = "link" \/ MountPoint(r.fd, "b", r.st) then
            outcome := IF round = 1 THEN "planrefused" ELSE "refused";
            goto Finish;
        else
            \* The act compares with the answered plan's (dev, ino): the plan
            \* made again keeps the first round's (rechecked starts from a
            \* clone of shown, and clean_execute_until acts on its idents).
            if round = 1 then
                plan := [ident |-> r.st.ident, kind |-> r.st.kind];
            end if;
            pfd := r.fd;
        end if;
    end with;
P_table:
    \* read_item's holds_mount (clean.rs): for the Trash, a directory the
    \* mount table lists a mount point in (refusal, as a mount_point).
    if Method = "trash" /\ plan.kind = "dir" /\ TableAt(FdPath(pfd, "b")) then
        outcome := IF round = 1 THEN "planrefused" ELSE "refused";
        goto Finish;
    end if;
P_walk:
    \* judged (clean.rs): a directory is measured by a walk of it, held open
    \* as the plan's entry (hold, hold_as), that stays on its volume
    \* (walk_options' one_file_system) and is told of each mount it does not
    \* enter (walked_by's Skipped arm); for the Trash a mount met refuses the
    \* item (judged's mount_point). A folder with more than one hard link
    \* that the walk meets (walked_by's linked) refuses the item by either
    \* method (hard_linked_folder): the tree holds none, and the other
    \* program makes none, so that refusal decides nothing here.
    with r = PlanLook do
        if plan.kind = "dir" /\ (r.err # "ok" \/ r.st.ident # plan.ident \/ r.st.kind # "dir") then
            outcome := IF round = 1 THEN "planfailed" ELSE "changed";
            goto Finish;
        elsif plan.kind = "dir" /\ Method = "trash" /\ WalkMeets(r.st.obj) then
            outcome := IF round = 1 THEN "planrefused" ELSE "refused";
            goto Finish;
        elsif Recheck /\ round = 1 then
            round := 2;
            goto P_read;
        elsif Method = "permanent" then
            goto D_open;
        elsif plan.kind = "dir" then
            goto N_open;
        elsif Platform = "linux" then
            goto L_open;
        else
            goto M_open;
        end if;
    end with;

\* ---- The Trash: no_mount_in, for a directory (trash, clean.rs) ----
N_open:
    \* no_mount_in (clean.rs): CheckedDir::open(parent) (unlink.rs, through
    \* its walk), "a" from "/" with O_NOFOLLOW.
    with r = WayOpen do
        wayLink := wayLink \/ (r.err = "ok" /\ LinkOnWay);
        if r.err # "ok" then
            outcome := "changed";
            goto Finish;
        else
            fdN := r.fd;
        end if;
    end with;
N_stat:
    \* holding.stat(name) is the plan's (dev, ino) (no_mount_in)
    with s = StatAt(fdN, "b") do
        seen := s.obj;
        if s.err # "ok" \/ s.ident # plan.ident then
            outcome := "changed";
            goto Finish;
        end if;
    end with;
N_path:
    \* holding.mount_point_under(name) (no_mount_in; CheckedDir's, unlink.rs):
    \* fd_path(holding), the folder's path now, joined with the name ...
    npath := FdPath(fdN, "b");
N_table:
    \* ... then the mount table read (mount_point_under), for that path. For
    \* the properties: a mount in the item, which N_stat found at its name,
    \* is missed when the item is not at that path now, since a folder on it
    \* was renamed in between.
    readDone := TRUE;
    mounts := {[m EXCEPT !.missed = /\ m.listed
                                    /\ Ident(seen) = plan.ident
                                    /\ m.at \in Under(seen)
                                    /\ ~Lists(m, npath)] : m \in mounts};
    seen := None;
    if TableAt(npath) then
        outcome := "refused";
        goto Finish;
    elsif Platform = "linux" then
        goto L_open;
    else
        goto M_open;
    end if;

\* ---- The Trash on Linux: move_to_trash (lib.rs), linux/trash.rs ----
L_open:
    \* trash_to (linux/trash.rs): CheckedDir::open_with_top(dir) (unlink.rs);
    \* the home Trash, as it is on the folder's device (nearest_dev).
    with r = WayOpen do
        wayLink := wayLink \/ (r.err = "ok" /\ LinkOnWay);
        if r.err # "ok" then
            outcome := "changed";
            goto Finish;
        else
            fdP := r.fd;
        end if;
    end with;
L_check:
    \* trash_to's unlink::check_entry (linux/trash.rs; unlink.rs)
    with s = StatAt(fdP, "b") do
        if s.err # "ok" \/ s.ident # plan.ident then
            outcome := "changed";
            goto Finish;
        end if;
    end with;
L_rc_check:
    \* move_to (linux/trash.rs) makes the .trashinfo for the name tried
    \* and calls rename_checked (unlink.rs), whose checked()
    \* reads the entry again: the last compare before the rename.
    with s = StatAt(fdP, "b") do
        seen := s.obj;
        if s.err # "ok" \/ s.ident # plan.ident then
            outcome := "changed";
            goto Finish;
        elsif ~NoReplace then
            goto L_fb_lstat;
        end if;
    end with;
L_rename:
    \* rename_checked's rename_noreplace (unlink.rs): renameat2 RENAME_NOREPLACE
    \* of the folder's "b" into the Trash's files as TName[tn]. EEXIST is
    \* Taken: the next name (linux/trash.rs move_to's loop); ENOENT, the entry
    \* gone (rename_checked's checked() again); EXDEV or EBUSY, a failure.
    with o = EntryOf(fdP.obj, "b"), t = EntryOf("T", TName[tn]) do
        if o = None then
            outcome := "changed";
            goto Finish;
        elsif t # None then
            if tn = Len(TName) then
                outcome := "failed";
                goto Finish;
            else
                tn := tn + 1;
                goto L_rc_check;
            end if;
        elsif Covered(o) \/ fdP.mnt # TrashFd.mnt then
            outcome := "failed";
            goto Finish;
        else
            links := MoveLink(fdP.obj, "b", "T", TName[tn]);
            trashed := trashed \cup {o};
            mountsMoved := mountsMoved \cup MountsUnder(o);
            goto L_after;
        end if;
    end with;
L_fb_lstat:
    \* rename_noreplace's fallback (unlink.rs): renameat2 refused the
    \* flag (EINVAL, ENOSYS, EOPNOTSUPP); lstat_at of the new name: taken is EEXIST.
    if EntryOf("T", TName[tn]) # None then
        if tn = Len(TName) then
            outcome := "failed";
            goto Finish;
        else
            tn := tn + 1;
            goto L_rc_check;
        end if;
    else
        fbSlot := <<"T", TName[tn]>>;
        fbChanged := FALSE;
    end if;
L_fb_rename:
    \* the fallback's renameat (unlink.rs): what is at the name now is replaced.
    with o = EntryOf(fdP.obj, "b"), t = EntryOf("T", TName[tn]) do
        fbSlot := NoSlot;
        if o = None then
            outcome := "changed";
            goto Finish;
        elsif ~CanReplace(o, t) \/ Covered(o) \/ fdP.mnt # TrashFd.mnt then
            outcome := "failed";
            goto Finish;
        else
            links := RenameOver(fdP.obj, "b", "T", TName[tn]);
            trashed := trashed \cup {o};
            mountsMoved := mountsMoved \cup MountsUnder(o);
            removed := IF t = None THEN removed ELSE removed \cup {t};
            fbExcused := IF t # None /\ fbChanged THEN fbExcused \cup {t} ELSE fbExcused;
            goto L_after;
        end if;
    end with;
L_after:
    \* rename_checked's stat_after_move (unlink.rs): what moved, read at its new
    \* name through the Trash's descriptor; the plan's (dev, ino) is the item.
    with s = StatAt(TrashFd, TName[tn]) do
        if s.err = "ok" /\ s.ident = plan.ident then
            outcome := "trashed";
            goto Finish;
        elsif ~NoReplace then
            goto L_back_lstat;
        end if;
    end with;
L_back:
    \* rename_checked's rename_noreplace(to, from) (unlink.rs): moved back,
    \* never over an entry; EEXIST or ENOENT is RenameError::Stranded, whose
    \* message says to look in the Trash (linux/trash.rs move_to).
    with o = EntryOf("T", TName[tn]), t = EntryOf(fdP.obj, "b") do
        if o = None \/ t # None then
            outcome := "stranded";
            goto Finish;
        else
            links := MoveLink("T", TName[tn], fdP.obj, "b");
            trashed := trashed \ {o};
            mountsMoved := mountsMoved \ MountsUnder(o);
            outcome := "changed";
            goto Finish;
        end if;
    end with;
L_back_lstat:
    \* rename_noreplace's fallback on the way back: lstat_at of the item's name
    if EntryOf(fdP.obj, "b") # None then
        outcome := "stranded";
        goto Finish;
    else
        fbSlot := <<fdP.obj, "b">>;
        fbChanged := FALSE;
    end if;
L_back_rename:
    \* the fallback's renameat back: what is at the item's name now goes
    with o = EntryOf("T", TName[tn]), t = EntryOf(fdP.obj, "b") do
        fbSlot := NoSlot;
        if o = None \/ ~CanReplace(o, t) then
            outcome := "stranded";
            goto Finish;
        else
            links := RenameOver("T", TName[tn], fdP.obj, "b");
            trashed := trashed \ {o};
            mountsMoved := mountsMoved \ MountsUnder(o);
            removed := IF t = None THEN removed ELSE removed \cup {t};
            fbExcused := IF t # None /\ fbChanged THEN fbExcused \cup {t} ELSE fbExcused;
            outcome := "changed";
            goto Finish;
        end if;
    end with;

\* ---- The Trash on macOS: trash and move_held (macos/trash.rs) ----
M_open:
    \* trash (macos/trash.rs): CheckedDir::open(parent), held until the move
    \* is checked; move_held's dir_by_id names it /.vol/<device>/<inode>.
    with r = WayOpen do
        wayLink := wayLink \/ (r.err = "ok" /\ LinkOnWay);
        if r.err # "ok" then
            outcome := "changed";
            goto Finish;
        else
            fdP := r.fd;
        end if;
    end with;
M_ident:
    \* move_held's ident(&url), the url by_id.join(name) (macos/trash.rs):
    \* what that name leads to now is the plan's (dev, ino). The code looks up
    \* the /.vol path, as the move does (the folder's id to its path, then that
    \* path); the model reads the name through the held folder (see M_entry).
    with s = StatAt(fdP, "b") do
        if s.err # "ok" \/ s.ident # plan.ident then
            outcome := "changed";
            goto Finish;
        end if;
    end with;
M_entry:
    \* move_held's entry_id (macos/trash.rs): the entry's own id, read through
    \* the held folder, with the plan's inode. The code answers the plan's
    \* inode when the read fails (read.is_err()); the model stops here, as
    \* changed. With both read as the code reads them (M_ident through the
    \* path, a failed read here going on with that inode as the id), the
    \* macos and macos-dir configs still pass: M_check judges by the id.
    \* The last compare before the move.
    with s = StatAt(fdP, "b") do
        seen := s.obj;
        if s.err # "ok" \/ s.ident[2] # plan.ident[2] then
            outcome := "changed";
            goto Finish;
        else
            id := s.obj;
        end if;
    end with;
M_resolve:
    \* trash_item (macos/trash.rs): NSFileManager moves by_id/name; inside
    \* that one rename the system turns the folder's id into its path ...
    path := PathOf(fdP.obj);
M_move:
    \* ... and looks that path up again from "/" (following a link where
    \* MacFollow), then moves the entry of the item's name there into the
    \* Trash, never over an entry; an error is a failure (move_held's Err arm).
    with d = IF path = None THEN None ELSE Resolve(path, MacFollow) do
        if d = None \/ ~HasFreeName("T") then
            outcome := "failed";
            goto Finish;
        else
            with o = EntryOf(d, "b") do
                if o = None \/ Covered(o) then
                    outcome := "failed";
                    goto Finish;
                else
                    links := MoveLink(d, "b", "T", FreeName("T"));
                    trashed := trashed \cup {o};
                    mountsMoved := mountsMoved \cup MountsUnder(o);
                    moved := o;
                end if;
            end with;
        end if;
    end with;
M_check:
    \* move_held's shown (macos/trash.rs): the planned entry, found by its id,
    \* is where the move says it put what it moved, or what is there has
    \* the plan's (dev, ino); otherwise a failure that says to look in the
    \* Trash (move_held's last answer), and nothing is moved back.
    if moved = id \/ Ident(moved) = plan.ident then
        outcome := "trashed";
    else
        outcome := "unshown";
    end if;
    goto Finish;

\* ---- --permanent: delete (clean.rs) ----
D_open:
    \* CheckedDir::open(parent) (delete; unlink.rs)
    with r = WayOpen do
        wayLink := wayLink \/ (r.err = "ok" /\ LinkOnWay);
        if r.err # "ok" then
            outcome := "changed";
            goto Finish;
        else
            fdP := r.fd;
        end if;
    end with;
D_check:
    \* unlink_checked or remove_dir_checked (unlink.rs): what checked() reads
    \* is the plan's (dev, ino); then its kind (stat.dir); a directory is no
    \* mount's root (stat.mount) and on its folder's device (stat.dev), or
    \* not_crossed answers. The last compare of what the name leads to.
    with s = StatAt(fdP, "b") do
        seen := s.obj;
        if s.err # "ok" \/ s.ident # plan.ident then
            outcome := "changed";
            goto Finish;
        elsif plan.kind # "dir" then
            if s.kind = "dir" then
                outcome := "changed";
                goto Finish;
            else
                goto D_unlink;
            end if;
        elsif s.kind # "dir" then
            outcome := "changed";
            goto Finish;
        elsif s.mount = "yes" \/ s.dev # Dev(fdP.obj) then
            outcome := "refused";
            goto Finish;
        else
            st := s;
            goto D_open_b;
        end if;
    end with;
D_unlink:
    \* unlink_checked's remove_at(parent, name, 0): the entry at the name now
    with o = EntryOf(fdP.obj, "b") do
        if o = None \/ Kind(o) = "dir" \/ Covered(o) then
            outcome := "changed";
            goto Finish;
        else
            links := links \ {<<fdP.obj, "b", o>>};
            removed := removed \cup {o};
            topRemoved := topRemoved \cup {o};
            outcome := "deleted";
            goto Finish;
        end if;
    end with;
D_open_b:
    \* remove_dir_checked's open_child (unlink.rs), stat_fd and the compare,
    \* and where statx did not say, MountCheck::check: the two descriptors'
    \* mount ids on Linux; nothing more on macOS. Between the compare and that
    \* check, macOS reads the folder's link count through its descriptor
    \* (one_link), and a folder with more than one is refused: the tree holds
    \* none, and the other program makes none, so that decides nothing here.
    with r = OpenDir(fdP, "b") do
        if r.err # "ok" \/ Ident(r.fd.obj) # plan.ident then
            outcome := "changed";
            goto Finish;
        elsif st.mount = "unknown" /\ Platform = "linux" /\ r.fd.mnt # fdP.mnt then
            outcome := "refused";
            goto Finish;
        else
            levels := << [fd |-> r.fd, names |-> << >>, name |-> None] >>;
            bHeld := TRUE;
        end if;
    end with;
E_list:
    \* empty's list (unlink.rs), of the item and of each directory it opens:
    \* the names, read whole before any is removed
    levels[Len(levels)].names :=
        LET ns == {l[2] : l \in {k \in links : k[1] = levels[Len(levels)].fd.obj}}
        IN CHOOSE q \in [1 .. Cardinality(ns) -> ns] :
               \A i, j \in 1 .. Cardinality(ns) : i < j => q[i] # q[j];
E_next:
    \* the next name (empty's level.names.next()), or the directory emptied
    if levels[Len(levels)].names = << >> then
        goto E_up;
    else
        cur := Head(levels[Len(levels)].names);
        levels[Len(levels)].names := Tail(levels[Len(levels)].names);
    end if;
E_stat:
    \* empty's stat_at (unlink.rs) through the directory's descriptor; gone
    \* (ENOENT) is passed over; a directory is no mount's root and on the
    \* level's device, or not_crossed answers.
    with s = StatAt(levels[Len(levels)].fd, cur) do
        if s.err # "ok" then
            goto E_next;
        elsif s.kind = "dir" then
            if s.mount = "yes" \/ s.dev # Dev(levels[Len(levels)].fd.obj) then
                outcome := "refused";
                goto Finish;
            else
                st := s;
                goto E_open;
            end if;
        else
            goto E_unlink;
        end if;
    end with;
E_open:
    \* empty's open_with(OPEN_DIR) (unlink.rs), stat_fd and the compare with
    \* what was just read, one_link (as in D_open_b), MountCheck::check where
    \* statx did not say; then its names (E_list).
    with r = OpenDir(levels[Len(levels)].fd, cur) do
        if r.err = "ENOENT" then
            goto E_next;
        elsif r.err # "ok" \/ Ident(r.fd.obj) # st.ident then
            outcome := "changed";
            goto Finish;
        elsif st.mount = "unknown" /\ Platform = "linux"
              /\ r.fd.mnt # levels[Len(levels)].fd.mnt then
            outcome := "refused";
            goto Finish;
        else
            levels := Append(levels, [fd |-> r.fd, names |-> << >>, name |-> cur]);
            goto E_list;
        end if;
    end with;
E_unlink:
    \* empty's remove_at(up, name, 0) (unlink.rs): the entry at the name now;
    \* ENOENT is gone either way, another error a failure.
    with o = EntryOf(levels[Len(levels)].fd.obj, cur) do
        if o = None then
            goto E_next;
        elsif Kind(o) = "dir" \/ Covered(o) then
            outcome := "failed";
            goto Finish;
        else
            links := links \ {<<levels[Len(levels)].fd.obj, cur, o>>};
            removed := removed \cup {o};
            across := across \/ levels[Len(levels)].fd.mnt # fdP.mnt;
            goto E_next;
        end if;
    end with;
E_up:
    \* emptied: closed, then empty's remove_at(up, name, AT_REMOVEDIR)
    \* (unlink.rs), ENOENT gone either way; the item's own is D_rmdir's.
    if Len(levels) = 1 then
        goto D_rmdir;
    else
        with lvl = levels[Len(levels)], up = levels[Len(levels) - 1],
             o = EntryOf(levels[Len(levels) - 1].fd.obj, levels[Len(levels)].name) do
            levels := SubSeq(levels, 1, Len(levels) - 1);
            if o = None then
                goto E_next;
            elsif Kind(o) # "dir" \/ Children({o}) # {} \/ Covered(o) then
                outcome := "failed";
                goto Finish;
            else
                links := links \ {<<up.fd.obj, lvl.name, o>>};
                removed := removed \cup {o};
                across := across \/ up.fd.mnt # fdP.mnt;
                goto E_next;
            end if;
        end with;
    end if;
D_rmdir:
    \* remove_dir_checked's remove_at(parent, name, AT_REMOVEDIR) (unlink.rs):
    \* the directory at the item's name now, if it is empty
    with o = EntryOf(fdP.obj, "b") do
        levels := << >>;
        bHeld := FALSE;
        if o = None then
            outcome := "changed";
            goto Finish;
        elsif Kind(o) # "dir" \/ Children({o}) # {} \/ Covered(o) then
            outcome := "failed";
            goto Finish;
        else
            links := links \ {<<fdP.obj, "b", o>>};
            removed := removed \cup {o};
            topRemoved := topRemoved \cup {o};
            outcome := "deleted";
            goto Finish;
        end if;
    end with;
Finish:
    cleanDone := TRUE;
end process;

\* The other program: each step one rename, exchange, unlink, mount,
\* unmount or new entry, in the folders it may write, while clean runs.
process Adv = "adv"
begin
A_step:
    while budget > 0 /\ ~cleanDone do
        \* from the plan's first look at the item on
        await plan.ident # None;
        either
            \* rename(2) to a free name
            with p \in WDirs, n \in Names, q \in ADirs, m \in Names do
                await /\ <<p, n>> # <<q, m>>
                      /\ EntryOf(p, n) # None /\ EntryOf(q, m) = None
                      /\ CanMove(EntryOf(p, n), p, q);
                links := MoveLink(p, n, q, m);
                fbChanged := fbChanged \/ fbSlot \in {<<p, n>>, <<q, m>>};
            end with;
        or
            \* renameat2(RENAME_EXCHANGE): two entries swapped at once
            with p \in WDirs, n \in Names, q \in WDirs, m \in Names do
                await /\ <<p, n>> # <<q, m>>
                      /\ EntryOf(p, n) # None /\ EntryOf(q, m) # None
                      /\ CanMove(EntryOf(p, n), p, q) /\ CanMove(EntryOf(q, m), q, p);
                links := (links \ {<<p, n, EntryOf(p, n)>>, <<q, m, EntryOf(q, m)>>})
                         \cup {<<q, m, EntryOf(p, n)>>, <<p, n, EntryOf(q, m)>>};
                fbChanged := fbChanged \/ fbSlot \in {<<p, n>>, <<q, m>>};
            end with;
        or
            \* unlink(2), or rmdir(2) of an empty directory
            with p \in WDirs, n \in Names do
                await /\ EntryOf(p, n) # None /\ ~Covered(EntryOf(p, n))
                      /\ Children({EntryOf(p, n)}) = {};
                links := links \ {<<p, n, EntryOf(p, n)>>};
                fbChanged := fbChanged \/ fbSlot = <<p, n>>;
            end with;
        or
            \* mount(2) of its volume on a directory (FUSE, hdiutil -mountpoint)
            with at \in AdvMounts do
                await /\ Linked(at) /\ ~Covered(at)
                      /\ ~\E m \in mounts : m.id = 2;
                mounts := mounts \cup {[at |-> at, root |-> "MR", id |-> 2,
                                        listed |-> TRUE, late |-> readDone,
                                        missed |-> FALSE]};
            end with;
        or
            \* root's bind mount of a directory on itself, after the plan and
            \* before the act
            with b \in Binds do
                await /\ pc["clean"] \in ActStart
                      /\ Linked(b) /\ ~Covered(b) /\ ~\E m \in mounts : m.id = 4;
                mounts := mounts \cup {[at |-> b, root |-> b, id |-> 4,
                                        listed |-> TRUE, late |-> readDone,
                                        missed |-> FALSE]};
            end with;
        or
            \* umount(2)
            with m \in {k \in mounts : k.id \in {2, 4}} do
                mounts := mounts \ {m};
            end with;
        or
            \* a new entry given the item's inode number, once nothing holds it
            await AdvReuse /\ ~Linked("B") /\ ~bHeld /\ ~Linked("RB");
            with p \in ADirs, n \in Names do
                await EntryOf(p, n) = None;
                links := links \cup {<<p, n, "RB">>};
                fbChanged := fbChanged \/ fbSlot = <<p, n>>;
            end with;
        end either;
        budget := budget - 1;
    end while;
end process;

end algorithm; *)
\* BEGIN TRANSLATION
VARIABLES links, mounts, budget, plan, outcome, readDone, bHeld, fbSlot, 
          fbChanged, seen, removed, topRemoved, across, wayLink, trashed, 
          mountsMoved, fbExcused, cleanDone, pc

(* define statement *)
EntryOf(p, n) ==
    LET ls == {l \in links : l[1] = p /\ l[2] = n}
    IN IF ls = {} THEN None ELSE (CHOOSE l \in ls : TRUE)[3]
Linked(o) == \E l \in links : l[3] = o
Children(S) == {l[3] : l \in {k \in links : k[1] \in S}}

Under(o) == LET d1 == {o} \cup Children({o})
                d2 == d1 \cup Children(d1)
                d3 == d2 \cup Children(d2)
            IN d3 \cup Children(d3)
Covered(o) == \E m \in mounts : m.at = o
Over(o) == CHOOSE m \in mounts : m.at = o

Look(p, n) == LET o == EntryOf(p, n)
              IN IF o # None /\ Covered(o) THEN Over(o).root ELSE o


OpenDir(fd, n) ==
    LET o == Look(fd.obj, n)
        e == EntryOf(fd.obj, n)
    IN IF o = None THEN [err |-> "ENOENT", fd |-> NoFd]
       ELSE IF Kind(o) = "link" THEN [err |-> "ELOOP", fd |-> NoFd]
       ELSE IF Kind(o) # "dir" THEN [err |-> "ENOTDIR", fd |-> NoFd]
       ELSE [err |-> "ok",
             fd |-> [obj |-> o, mnt |-> IF Covered(e) THEN Over(e).id ELSE fd.mnt]]

WayOpen == OpenDir(RootFd, "a")


StatAt(fd, n) ==
    LET o == Look(fd.obj, n)
    IN IF o = None THEN [NoStat EXCEPT !.err = "ENOENT"]
       ELSE [err |-> "ok", obj |-> o, ident |-> Ident(o), kind |-> Kind(o),
             dev |-> Dev(o),
             mount |-> IF ~MountRootFlag THEN "unknown"
                       ELSE IF Covered(EntryOf(fd.obj, n)) THEN "yes" ELSE "no"]


MountPoint(fd, n, s) == Covered(EntryOf(fd.obj, n)) \/ (s.kind = "dir" /\ s.dev # Dev(fd.obj))


WalkMeets(o) == \E m \in mounts : m.at \in Under(o) \ {o}

PlanLook == LET r == WayOpen
            IN IF r.err = "ENOENT" THEN [err |-> "notfound", st |-> NoStat, fd |-> NoFd]
               ELSE IF r.err # "ok" THEN [err |-> "changed", st |-> NoStat, fd |-> NoFd]
               ELSE LET s == StatAt(r.fd, "b")
                    IN IF s.err # "ok" THEN [err |-> "notfound", st |-> s, fd |-> r.fd]
                       ELSE [err |-> "ok", st |-> s, fd |-> r.fd]
LinkOnWay == Kind(EntryOf("R", "a")) = "link"
MoveLink(p, n, q, m) == LET o == EntryOf(p, n)
                        IN (links \ {<<p, n, o>>}) \cup {<<q, m, o>>}

RenameOver(p, n, q, m) == LET o == EntryOf(p, n)
                              t == EntryOf(q, m)
                          IN (links \ {<<p, n, o>>, <<q, m, t>>}) \cup {<<q, m, o>>}
CanReplace(o, t) ==
    \/ t = None
    \/ /\ ~Covered(t)
       /\ \/ Kind(o) = "dir" /\ Kind(t) = "dir" /\ Children({t}) = {}
          \/ Kind(o) # "dir" /\ Kind(t) # "dir"
MountsUnder(o) == {m \in mounts : m.at \in Under(o)}



ParentOf(o) == LET ls == {l \in links : l[3] = o}
               IN IF ls = {} THEN None ELSE (CHOOSE l \in ls : TRUE)[1]
NameOf(o) == (CHOOSE l \in links : l[3] = o)[2]
PathOf(o) ==
    LET p1 == ParentOf(o)
        p2 == IF p1 \in {None, "R"} THEN None ELSE ParentOf(p1)
        p3 == IF p2 \in {None, "R"} THEN None ELSE ParentOf(p2)
        p4 == IF p3 \in {None, "R"} THEN None ELSE ParentOf(p3)
    IN IF o = "R" THEN << >>
       ELSE IF p1 = None THEN None
       ELSE IF p1 = "R" THEN << NameOf(o) >>
       ELSE IF p2 = None THEN None
       ELSE IF p2 = "R" THEN << NameOf(p1), NameOf(o) >>
       ELSE IF p3 = None THEN None
       ELSE IF p3 = "R" THEN << NameOf(p2), NameOf(p1), NameOf(o) >>
       ELSE IF p4 = "R" THEN << NameOf(p3), NameOf(p2), NameOf(p1), NameOf(o) >>
       ELSE None


FdPath(fd, n) == LET q == PathOf(fd.obj) IN IF q = None THEN None ELSE Append(q, n)
PrefixOf(q, r) == Len(q) <= Len(r) /\ SubSeq(r, 1, Len(q)) = q


Lists(m, q) == q # None /\ m.listed /\ PathOf(m.at) # None /\ PrefixOf(q, PathOf(m.at))
TableAt(q) == \E m \in mounts : Lists(m, q)
Step(d, n, follow) ==
    LET o == IF d = None THEN None ELSE Look(d, n)
    IN IF o = None THEN None
       ELSE IF Kind(o) = "link" THEN (IF follow THEN Target(o) ELSE None)
       ELSE IF Kind(o) = "dir" THEN o ELSE None
Resolve(path, follow) ==
    LET d1 == IF Len(path) >= 1 THEN Step("R", path[1], follow) ELSE "R"
        d2 == IF Len(path) >= 2 THEN Step(d1, path[2], follow) ELSE d1
    IN IF Len(path) >= 3 THEN Step(d2, path[3], follow) ELSE d2
FreeName(d) == CHOOSE n \in {"b", "b2"} : EntryOf(d, n) = None
HasFreeName(d) == EntryOf(d, "b") = None \/ EntryOf(d, "b2") = None

WDirs == {o \in AdvWrites : (o = "R" \/ Linked(o)) /\ Kind(o) = "dir" /\ ~Covered(o)}
ADirs == WDirs \cup {o \in AdvAdds : Linked(o) /\ ~Covered(o)}



CanMove(o, p, q) == /\ ~Covered(o)
                    /\ p = q \/ Kind(o) # "dir" \/ o \in AdvWrites
                    /\ q \notin Under(o)

VARIABLES round, pfd, fdN, fdP, st, tn, id, path, npath, moved, levels, cur

vars == << links, mounts, budget, plan, outcome, readDone, bHeld, fbSlot, 
           fbChanged, seen, removed, topRemoved, across, wayLink, trashed, 
           mountsMoved, fbExcused, cleanDone, pc, round, pfd, fdN, fdP, st, 
           tn, id, path, npath, moved, levels, cur >>

ProcSet == {"clean"} \cup {"adv"}

Init == (* Global variables *)
        /\ links = InitLinks
        /\ mounts = InitMounts
        /\ budget = Budget
        /\ plan = [ident |-> None, kind |-> None]
        /\ outcome = "running"
        /\ readDone = FALSE
        /\ bHeld = FALSE
        /\ fbSlot = NoSlot
        /\ fbChanged = FALSE
        /\ seen = None
        /\ removed = {}
        /\ topRemoved = {}
        /\ across = FALSE
        /\ wayLink = FALSE
        /\ trashed = {}
        /\ mountsMoved = {}
        /\ fbExcused = {}
        /\ cleanDone = FALSE
        (* Process Clean *)
        /\ round = 1
        /\ pfd = NoFd
        /\ fdN = NoFd
        /\ fdP = NoFd
        /\ st = NoStat
        /\ tn = 1
        /\ id = None
        /\ path = << >>
        /\ npath = << >>
        /\ moved = None
        /\ levels = << >>
        /\ cur = None
        /\ pc = [self \in ProcSet |-> CASE self = "clean" -> "P_read"
                                        [] self = "adv" -> "A_step"]

P_read == /\ pc["clean"] = "P_read"
          /\ LET r == PlanLook IN
               IF r.err # "ok"
                  THEN /\ outcome' = (IF round = 1 THEN "planfailed" ELSE "changed")
                       /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                       /\ UNCHANGED << plan, pfd >>
                  ELSE /\ IF round = 2 /\ r.st.ident # plan.ident
                             THEN /\ outcome' = "changed"
                                  /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                  /\ UNCHANGED << plan, pfd >>
                             ELSE /\ IF r.st.kind = "link" \/ MountPoint(r.fd, "b", r.st)
                                        THEN /\ outcome' = (IF round = 1 THEN "planrefused" ELSE "refused")
                                             /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                             /\ UNCHANGED << plan, pfd >>
                                        ELSE /\ IF round = 1
                                                   THEN /\ plan' = [ident |-> r.st.ident, kind |-> r.st.kind]
                                                   ELSE /\ TRUE
                                                        /\ plan' = plan
                                             /\ pfd' = r.fd
                                             /\ pc' = [pc EXCEPT !["clean"] = "P_table"]
                                             /\ UNCHANGED outcome
          /\ UNCHANGED << links, mounts, budget, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          wayLink, trashed, mountsMoved, fbExcused, cleanDone, 
                          round, fdN, fdP, st, tn, id, path, npath, moved, 
                          levels, cur >>

P_table == /\ pc["clean"] = "P_table"
           /\ IF Method = "trash" /\ plan.kind = "dir" /\ TableAt(FdPath(pfd, "b"))
                 THEN /\ outcome' = (IF round = 1 THEN "planrefused" ELSE "refused")
                      /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                 ELSE /\ pc' = [pc EXCEPT !["clean"] = "P_walk"]
                      /\ UNCHANGED outcome
           /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                           fbSlot, fbChanged, seen, removed, topRemoved, 
                           across, wayLink, trashed, mountsMoved, fbExcused, 
                           cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                           npath, moved, levels, cur >>

P_walk == /\ pc["clean"] = "P_walk"
          /\ LET r == PlanLook IN
               IF plan.kind = "dir" /\ (r.err # "ok" \/ r.st.ident # plan.ident \/ r.st.kind # "dir")
                  THEN /\ outcome' = (IF round = 1 THEN "planfailed" ELSE "changed")
                       /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                       /\ round' = round
                  ELSE /\ IF plan.kind = "dir" /\ Method = "trash" /\ WalkMeets(r.st.obj)
                             THEN /\ outcome' = (IF round = 1 THEN "planrefused" ELSE "refused")
                                  /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                  /\ round' = round
                             ELSE /\ IF Recheck /\ round = 1
                                        THEN /\ round' = 2
                                             /\ pc' = [pc EXCEPT !["clean"] = "P_read"]
                                        ELSE /\ IF Method = "permanent"
                                                   THEN /\ pc' = [pc EXCEPT !["clean"] = "D_open"]
                                                   ELSE /\ IF plan.kind = "dir"
                                                              THEN /\ pc' = [pc EXCEPT !["clean"] = "N_open"]
                                                              ELSE /\ IF Platform = "linux"
                                                                         THEN /\ pc' = [pc EXCEPT !["clean"] = "L_open"]
                                                                         ELSE /\ pc' = [pc EXCEPT !["clean"] = "M_open"]
                                             /\ round' = round
                                  /\ UNCHANGED outcome
          /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          wayLink, trashed, mountsMoved, fbExcused, cleanDone, 
                          pfd, fdN, fdP, st, tn, id, path, npath, moved, 
                          levels, cur >>

N_open == /\ pc["clean"] = "N_open"
          /\ LET r == WayOpen IN
               /\ wayLink' = (wayLink \/ (r.err = "ok" /\ LinkOnWay))
               /\ IF r.err # "ok"
                     THEN /\ outcome' = "changed"
                          /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                          /\ fdN' = fdN
                     ELSE /\ fdN' = r.fd
                          /\ pc' = [pc EXCEPT !["clean"] = "N_stat"]
                          /\ UNCHANGED outcome
          /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          trashed, mountsMoved, fbExcused, cleanDone, round, 
                          pfd, fdP, st, tn, id, path, npath, moved, levels, 
                          cur >>

N_stat == /\ pc["clean"] = "N_stat"
          /\ LET s == StatAt(fdN, "b") IN
               /\ seen' = s.obj
               /\ IF s.err # "ok" \/ s.ident # plan.ident
                     THEN /\ outcome' = "changed"
                          /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                     ELSE /\ pc' = [pc EXCEPT !["clean"] = "N_path"]
                          /\ UNCHANGED outcome
          /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, removed, topRemoved, across, wayLink, 
                          trashed, mountsMoved, fbExcused, cleanDone, round, 
                          pfd, fdN, fdP, st, tn, id, path, npath, moved, 
                          levels, cur >>

N_path == /\ pc["clean"] = "N_path"
          /\ npath' = FdPath(fdN, "b")
          /\ pc' = [pc EXCEPT !["clean"] = "N_table"]
          /\ UNCHANGED << links, mounts, budget, plan, outcome, readDone, 
                          bHeld, fbSlot, fbChanged, seen, removed, topRemoved, 
                          across, wayLink, trashed, mountsMoved, fbExcused, 
                          cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                          moved, levels, cur >>

N_table == /\ pc["clean"] = "N_table"
           /\ readDone' = TRUE
           /\ mounts' = {[m EXCEPT !.missed = /\ m.listed
                                              /\ Ident(seen) = plan.ident
                                              /\ m.at \in Under(seen)
                                              /\ ~Lists(m, npath)] : m \in mounts}
           /\ seen' = None
           /\ IF TableAt(npath)
                 THEN /\ outcome' = "refused"
                      /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                 ELSE /\ IF Platform = "linux"
                            THEN /\ pc' = [pc EXCEPT !["clean"] = "L_open"]
                            ELSE /\ pc' = [pc EXCEPT !["clean"] = "M_open"]
                      /\ UNCHANGED outcome
           /\ UNCHANGED << links, budget, plan, bHeld, fbSlot, fbChanged, 
                           removed, topRemoved, across, wayLink, trashed, 
                           mountsMoved, fbExcused, cleanDone, round, pfd, fdN, 
                           fdP, st, tn, id, path, npath, moved, levels, cur >>

L_open == /\ pc["clean"] = "L_open"
          /\ LET r == WayOpen IN
               /\ wayLink' = (wayLink \/ (r.err = "ok" /\ LinkOnWay))
               /\ IF r.err # "ok"
                     THEN /\ outcome' = "changed"
                          /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                          /\ fdP' = fdP
                     ELSE /\ fdP' = r.fd
                          /\ pc' = [pc EXCEPT !["clean"] = "L_check"]
                          /\ UNCHANGED outcome
          /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          trashed, mountsMoved, fbExcused, cleanDone, round, 
                          pfd, fdN, st, tn, id, path, npath, moved, levels, 
                          cur >>

L_check == /\ pc["clean"] = "L_check"
           /\ LET s == StatAt(fdP, "b") IN
                IF s.err # "ok" \/ s.ident # plan.ident
                   THEN /\ outcome' = "changed"
                        /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                   ELSE /\ pc' = [pc EXCEPT !["clean"] = "L_rc_check"]
                        /\ UNCHANGED outcome
           /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                           fbSlot, fbChanged, seen, removed, topRemoved, 
                           across, wayLink, trashed, mountsMoved, fbExcused, 
                           cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                           npath, moved, levels, cur >>

L_rc_check == /\ pc["clean"] = "L_rc_check"
              /\ LET s == StatAt(fdP, "b") IN
                   /\ seen' = s.obj
                   /\ IF s.err # "ok" \/ s.ident # plan.ident
                         THEN /\ outcome' = "changed"
                              /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                         ELSE /\ IF ~NoReplace
                                    THEN /\ pc' = [pc EXCEPT !["clean"] = "L_fb_lstat"]
                                    ELSE /\ pc' = [pc EXCEPT !["clean"] = "L_rename"]
                              /\ UNCHANGED outcome
              /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                              fbSlot, fbChanged, removed, topRemoved, across, 
                              wayLink, trashed, mountsMoved, fbExcused, 
                              cleanDone, round, pfd, fdN, fdP, st, tn, id, 
                              path, npath, moved, levels, cur >>

L_rename == /\ pc["clean"] = "L_rename"
            /\ LET o == EntryOf(fdP.obj, "b") IN
                 LET t == EntryOf("T", TName[tn]) IN
                   IF o = None
                      THEN /\ outcome' = "changed"
                           /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                           /\ UNCHANGED << links, trashed, mountsMoved, tn >>
                      ELSE /\ IF t # None
                                 THEN /\ IF tn = Len(TName)
                                            THEN /\ outcome' = "failed"
                                                 /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                                 /\ tn' = tn
                                            ELSE /\ tn' = tn + 1
                                                 /\ pc' = [pc EXCEPT !["clean"] = "L_rc_check"]
                                                 /\ UNCHANGED outcome
                                      /\ UNCHANGED << links, trashed, 
                                                      mountsMoved >>
                                 ELSE /\ IF Covered(o) \/ fdP.mnt # TrashFd.mnt
                                            THEN /\ outcome' = "failed"
                                                 /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                                 /\ UNCHANGED << links, 
                                                                 trashed, 
                                                                 mountsMoved >>
                                            ELSE /\ links' = MoveLink(fdP.obj, "b", "T", TName[tn])
                                                 /\ trashed' = (trashed \cup {o})
                                                 /\ mountsMoved' = (mountsMoved \cup MountsUnder(o))
                                                 /\ pc' = [pc EXCEPT !["clean"] = "L_after"]
                                                 /\ UNCHANGED outcome
                                      /\ tn' = tn
            /\ UNCHANGED << mounts, budget, plan, readDone, bHeld, fbSlot, 
                            fbChanged, seen, removed, topRemoved, across, 
                            wayLink, fbExcused, cleanDone, round, pfd, fdN, 
                            fdP, st, id, path, npath, moved, levels, cur >>

L_fb_lstat == /\ pc["clean"] = "L_fb_lstat"
              /\ IF EntryOf("T", TName[tn]) # None
                    THEN /\ IF tn = Len(TName)
                               THEN /\ outcome' = "failed"
                                    /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                    /\ tn' = tn
                               ELSE /\ tn' = tn + 1
                                    /\ pc' = [pc EXCEPT !["clean"] = "L_rc_check"]
                                    /\ UNCHANGED outcome
                         /\ UNCHANGED << fbSlot, fbChanged >>
                    ELSE /\ fbSlot' = <<"T", TName[tn]>>
                         /\ fbChanged' = FALSE
                         /\ pc' = [pc EXCEPT !["clean"] = "L_fb_rename"]
                         /\ UNCHANGED << outcome, tn >>
              /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                              seen, removed, topRemoved, across, wayLink, 
                              trashed, mountsMoved, fbExcused, cleanDone, 
                              round, pfd, fdN, fdP, st, id, path, npath, moved, 
                              levels, cur >>

L_fb_rename == /\ pc["clean"] = "L_fb_rename"
               /\ LET o == EntryOf(fdP.obj, "b") IN
                    LET t == EntryOf("T", TName[tn]) IN
                      /\ fbSlot' = NoSlot
                      /\ IF o = None
                            THEN /\ outcome' = "changed"
                                 /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                 /\ UNCHANGED << links, removed, trashed, 
                                                 mountsMoved, fbExcused >>
                            ELSE /\ IF ~CanReplace(o, t) \/ Covered(o) \/ fdP.mnt # TrashFd.mnt
                                       THEN /\ outcome' = "failed"
                                            /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                            /\ UNCHANGED << links, removed, 
                                                            trashed, 
                                                            mountsMoved, 
                                                            fbExcused >>
                                       ELSE /\ links' = RenameOver(fdP.obj, "b", "T", TName[tn])
                                            /\ trashed' = (trashed \cup {o})
                                            /\ mountsMoved' = (mountsMoved \cup MountsUnder(o))
                                            /\ removed' = (IF t = None THEN removed ELSE removed \cup {t})
                                            /\ fbExcused' = (IF t # None /\ fbChanged THEN fbExcused \cup {t} ELSE fbExcused)
                                            /\ pc' = [pc EXCEPT !["clean"] = "L_after"]
                                            /\ UNCHANGED outcome
               /\ UNCHANGED << mounts, budget, plan, readDone, bHeld, 
                               fbChanged, seen, topRemoved, across, wayLink, 
                               cleanDone, round, pfd, fdN, fdP, st, tn, id, 
                               path, npath, moved, levels, cur >>

L_after == /\ pc["clean"] = "L_after"
           /\ LET s == StatAt(TrashFd, TName[tn]) IN
                IF s.err = "ok" /\ s.ident = plan.ident
                   THEN /\ outcome' = "trashed"
                        /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                   ELSE /\ IF ~NoReplace
                              THEN /\ pc' = [pc EXCEPT !["clean"] = "L_back_lstat"]
                              ELSE /\ pc' = [pc EXCEPT !["clean"] = "L_back"]
                        /\ UNCHANGED outcome
           /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                           fbSlot, fbChanged, seen, removed, topRemoved, 
                           across, wayLink, trashed, mountsMoved, fbExcused, 
                           cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                           npath, moved, levels, cur >>

L_back == /\ pc["clean"] = "L_back"
          /\ LET o == EntryOf("T", TName[tn]) IN
               LET t == EntryOf(fdP.obj, "b") IN
                 IF o = None \/ t # None
                    THEN /\ outcome' = "stranded"
                         /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                         /\ UNCHANGED << links, trashed, mountsMoved >>
                    ELSE /\ links' = MoveLink("T", TName[tn], fdP.obj, "b")
                         /\ trashed' = trashed \ {o}
                         /\ mountsMoved' = mountsMoved \ MountsUnder(o)
                         /\ outcome' = "changed"
                         /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
          /\ UNCHANGED << mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          wayLink, fbExcused, cleanDone, round, pfd, fdN, fdP, 
                          st, tn, id, path, npath, moved, levels, cur >>

L_back_lstat == /\ pc["clean"] = "L_back_lstat"
                /\ IF EntryOf(fdP.obj, "b") # None
                      THEN /\ outcome' = "stranded"
                           /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                           /\ UNCHANGED << fbSlot, fbChanged >>
                      ELSE /\ fbSlot' = <<fdP.obj, "b">>
                           /\ fbChanged' = FALSE
                           /\ pc' = [pc EXCEPT !["clean"] = "L_back_rename"]
                           /\ UNCHANGED outcome
                /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                                seen, removed, topRemoved, across, wayLink, 
                                trashed, mountsMoved, fbExcused, cleanDone, 
                                round, pfd, fdN, fdP, st, tn, id, path, npath, 
                                moved, levels, cur >>

L_back_rename == /\ pc["clean"] = "L_back_rename"
                 /\ LET o == EntryOf("T", TName[tn]) IN
                      LET t == EntryOf(fdP.obj, "b") IN
                        /\ fbSlot' = NoSlot
                        /\ IF o = None \/ ~CanReplace(o, t)
                              THEN /\ outcome' = "stranded"
                                   /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                   /\ UNCHANGED << links, removed, trashed, 
                                                   mountsMoved, fbExcused >>
                              ELSE /\ links' = RenameOver("T", TName[tn], fdP.obj, "b")
                                   /\ trashed' = trashed \ {o}
                                   /\ mountsMoved' = mountsMoved \ MountsUnder(o)
                                   /\ removed' = (IF t = None THEN removed ELSE removed \cup {t})
                                   /\ fbExcused' = (IF t # None /\ fbChanged THEN fbExcused \cup {t} ELSE fbExcused)
                                   /\ outcome' = "changed"
                                   /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                 /\ UNCHANGED << mounts, budget, plan, readDone, bHeld, 
                                 fbChanged, seen, topRemoved, across, wayLink, 
                                 cleanDone, round, pfd, fdN, fdP, st, tn, id, 
                                 path, npath, moved, levels, cur >>

M_open == /\ pc["clean"] = "M_open"
          /\ LET r == WayOpen IN
               /\ wayLink' = (wayLink \/ (r.err = "ok" /\ LinkOnWay))
               /\ IF r.err # "ok"
                     THEN /\ outcome' = "changed"
                          /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                          /\ fdP' = fdP
                     ELSE /\ fdP' = r.fd
                          /\ pc' = [pc EXCEPT !["clean"] = "M_ident"]
                          /\ UNCHANGED outcome
          /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          trashed, mountsMoved, fbExcused, cleanDone, round, 
                          pfd, fdN, st, tn, id, path, npath, moved, levels, 
                          cur >>

M_ident == /\ pc["clean"] = "M_ident"
           /\ LET s == StatAt(fdP, "b") IN
                IF s.err # "ok" \/ s.ident # plan.ident
                   THEN /\ outcome' = "changed"
                        /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                   ELSE /\ pc' = [pc EXCEPT !["clean"] = "M_entry"]
                        /\ UNCHANGED outcome
           /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                           fbSlot, fbChanged, seen, removed, topRemoved, 
                           across, wayLink, trashed, mountsMoved, fbExcused, 
                           cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                           npath, moved, levels, cur >>

M_entry == /\ pc["clean"] = "M_entry"
           /\ LET s == StatAt(fdP, "b") IN
                /\ seen' = s.obj
                /\ IF s.err # "ok" \/ s.ident[2] # plan.ident[2]
                      THEN /\ outcome' = "changed"
                           /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                           /\ id' = id
                      ELSE /\ id' = s.obj
                           /\ pc' = [pc EXCEPT !["clean"] = "M_resolve"]
                           /\ UNCHANGED outcome
           /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                           fbSlot, fbChanged, removed, topRemoved, across, 
                           wayLink, trashed, mountsMoved, fbExcused, cleanDone, 
                           round, pfd, fdN, fdP, st, tn, path, npath, moved, 
                           levels, cur >>

M_resolve == /\ pc["clean"] = "M_resolve"
             /\ path' = PathOf(fdP.obj)
             /\ pc' = [pc EXCEPT !["clean"] = "M_move"]
             /\ UNCHANGED << links, mounts, budget, plan, outcome, readDone, 
                             bHeld, fbSlot, fbChanged, seen, removed, 
                             topRemoved, across, wayLink, trashed, mountsMoved, 
                             fbExcused, cleanDone, round, pfd, fdN, fdP, st, 
                             tn, id, npath, moved, levels, cur >>

M_move == /\ pc["clean"] = "M_move"
          /\ LET d == IF path = None THEN None ELSE Resolve(path, MacFollow) IN
               IF d = None \/ ~HasFreeName("T")
                  THEN /\ outcome' = "failed"
                       /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                       /\ UNCHANGED << links, trashed, mountsMoved, moved >>
                  ELSE /\ LET o == EntryOf(d, "b") IN
                            IF o = None \/ Covered(o)
                               THEN /\ outcome' = "failed"
                                    /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                    /\ UNCHANGED << links, trashed, 
                                                    mountsMoved, moved >>
                               ELSE /\ links' = MoveLink(d, "b", "T", FreeName("T"))
                                    /\ trashed' = (trashed \cup {o})
                                    /\ mountsMoved' = (mountsMoved \cup MountsUnder(o))
                                    /\ moved' = o
                                    /\ pc' = [pc EXCEPT !["clean"] = "M_check"]
                                    /\ UNCHANGED outcome
          /\ UNCHANGED << mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          wayLink, fbExcused, cleanDone, round, pfd, fdN, fdP, 
                          st, tn, id, path, npath, levels, cur >>

M_check == /\ pc["clean"] = "M_check"
           /\ IF moved = id \/ Ident(moved) = plan.ident
                 THEN /\ outcome' = "trashed"
                 ELSE /\ outcome' = "unshown"
           /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
           /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                           fbSlot, fbChanged, seen, removed, topRemoved, 
                           across, wayLink, trashed, mountsMoved, fbExcused, 
                           cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                           npath, moved, levels, cur >>

D_open == /\ pc["clean"] = "D_open"
          /\ LET r == WayOpen IN
               /\ wayLink' = (wayLink \/ (r.err = "ok" /\ LinkOnWay))
               /\ IF r.err # "ok"
                     THEN /\ outcome' = "changed"
                          /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                          /\ fdP' = fdP
                     ELSE /\ fdP' = r.fd
                          /\ pc' = [pc EXCEPT !["clean"] = "D_check"]
                          /\ UNCHANGED outcome
          /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          trashed, mountsMoved, fbExcused, cleanDone, round, 
                          pfd, fdN, st, tn, id, path, npath, moved, levels, 
                          cur >>

D_check == /\ pc["clean"] = "D_check"
           /\ LET s == StatAt(fdP, "b") IN
                /\ seen' = s.obj
                /\ IF s.err # "ok" \/ s.ident # plan.ident
                      THEN /\ outcome' = "changed"
                           /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                           /\ st' = st
                      ELSE /\ IF plan.kind # "dir"
                                 THEN /\ IF s.kind = "dir"
                                            THEN /\ outcome' = "changed"
                                                 /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                            ELSE /\ pc' = [pc EXCEPT !["clean"] = "D_unlink"]
                                                 /\ UNCHANGED outcome
                                      /\ st' = st
                                 ELSE /\ IF s.kind # "dir"
                                            THEN /\ outcome' = "changed"
                                                 /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                                 /\ st' = st
                                            ELSE /\ IF s.mount = "yes" \/ s.dev # Dev(fdP.obj)
                                                       THEN /\ outcome' = "refused"
                                                            /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                                            /\ st' = st
                                                       ELSE /\ st' = s
                                                            /\ pc' = [pc EXCEPT !["clean"] = "D_open_b"]
                                                            /\ UNCHANGED outcome
           /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, 
                           fbSlot, fbChanged, removed, topRemoved, across, 
                           wayLink, trashed, mountsMoved, fbExcused, cleanDone, 
                           round, pfd, fdN, fdP, tn, id, path, npath, moved, 
                           levels, cur >>

D_unlink == /\ pc["clean"] = "D_unlink"
            /\ LET o == EntryOf(fdP.obj, "b") IN
                 IF o = None \/ Kind(o) = "dir" \/ Covered(o)
                    THEN /\ outcome' = "changed"
                         /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                         /\ UNCHANGED << links, removed, topRemoved >>
                    ELSE /\ links' = links \ {<<fdP.obj, "b", o>>}
                         /\ removed' = (removed \cup {o})
                         /\ topRemoved' = (topRemoved \cup {o})
                         /\ outcome' = "deleted"
                         /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
            /\ UNCHANGED << mounts, budget, plan, readDone, bHeld, fbSlot, 
                            fbChanged, seen, across, wayLink, trashed, 
                            mountsMoved, fbExcused, cleanDone, round, pfd, fdN, 
                            fdP, st, tn, id, path, npath, moved, levels, cur >>

D_open_b == /\ pc["clean"] = "D_open_b"
            /\ LET r == OpenDir(fdP, "b") IN
                 IF r.err # "ok" \/ Ident(r.fd.obj) # plan.ident
                    THEN /\ outcome' = "changed"
                         /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                         /\ UNCHANGED << bHeld, levels >>
                    ELSE /\ IF st.mount = "unknown" /\ Platform = "linux" /\ r.fd.mnt # fdP.mnt
                               THEN /\ outcome' = "refused"
                                    /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                    /\ UNCHANGED << bHeld, levels >>
                               ELSE /\ levels' = << [fd |-> r.fd, names |-> << >>, name |-> None] >>
                                    /\ bHeld' = TRUE
                                    /\ pc' = [pc EXCEPT !["clean"] = "E_list"]
                                    /\ UNCHANGED outcome
            /\ UNCHANGED << links, mounts, budget, plan, readDone, fbSlot, 
                            fbChanged, seen, removed, topRemoved, across, 
                            wayLink, trashed, mountsMoved, fbExcused, 
                            cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                            npath, moved, cur >>

E_list == /\ pc["clean"] = "E_list"
          /\ levels' = [levels EXCEPT ![Len(levels)].names = LET ns == {l[2] : l \in {k \in links : k[1] = levels[Len(levels)].fd.obj}}
                                                             IN CHOOSE q \in [1 .. Cardinality(ns) -> ns] :
                                                                    \A i, j \in 1 .. Cardinality(ns) : i < j => q[i] # q[j]]
          /\ pc' = [pc EXCEPT !["clean"] = "E_next"]
          /\ UNCHANGED << links, mounts, budget, plan, outcome, readDone, 
                          bHeld, fbSlot, fbChanged, seen, removed, topRemoved, 
                          across, wayLink, trashed, mountsMoved, fbExcused, 
                          cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                          npath, moved, cur >>

E_next == /\ pc["clean"] = "E_next"
          /\ IF levels[Len(levels)].names = << >>
                THEN /\ pc' = [pc EXCEPT !["clean"] = "E_up"]
                     /\ UNCHANGED << levels, cur >>
                ELSE /\ cur' = Head(levels[Len(levels)].names)
                     /\ levels' = [levels EXCEPT ![Len(levels)].names = Tail(levels[Len(levels)].names)]
                     /\ pc' = [pc EXCEPT !["clean"] = "E_stat"]
          /\ UNCHANGED << links, mounts, budget, plan, outcome, readDone, 
                          bHeld, fbSlot, fbChanged, seen, removed, topRemoved, 
                          across, wayLink, trashed, mountsMoved, fbExcused, 
                          cleanDone, round, pfd, fdN, fdP, st, tn, id, path, 
                          npath, moved >>

E_stat == /\ pc["clean"] = "E_stat"
          /\ LET s == StatAt(levels[Len(levels)].fd, cur) IN
               IF s.err # "ok"
                  THEN /\ pc' = [pc EXCEPT !["clean"] = "E_next"]
                       /\ UNCHANGED << outcome, st >>
                  ELSE /\ IF s.kind = "dir"
                             THEN /\ IF s.mount = "yes" \/ s.dev # Dev(levels[Len(levels)].fd.obj)
                                        THEN /\ outcome' = "refused"
                                             /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                             /\ st' = st
                                        ELSE /\ st' = s
                                             /\ pc' = [pc EXCEPT !["clean"] = "E_open"]
                                             /\ UNCHANGED outcome
                             ELSE /\ pc' = [pc EXCEPT !["clean"] = "E_unlink"]
                                  /\ UNCHANGED << outcome, st >>
          /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          wayLink, trashed, mountsMoved, fbExcused, cleanDone, 
                          round, pfd, fdN, fdP, tn, id, path, npath, moved, 
                          levels, cur >>

E_open == /\ pc["clean"] = "E_open"
          /\ LET r == OpenDir(levels[Len(levels)].fd, cur) IN
               IF r.err = "ENOENT"
                  THEN /\ pc' = [pc EXCEPT !["clean"] = "E_next"]
                       /\ UNCHANGED << outcome, levels >>
                  ELSE /\ IF r.err # "ok" \/ Ident(r.fd.obj) # st.ident
                             THEN /\ outcome' = "changed"
                                  /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                  /\ UNCHANGED levels
                             ELSE /\ IF st.mount = "unknown" /\ Platform = "linux"
                                        /\ r.fd.mnt # levels[Len(levels)].fd.mnt
                                        THEN /\ outcome' = "refused"
                                             /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                             /\ UNCHANGED levels
                                        ELSE /\ levels' = Append(levels, [fd |-> r.fd, names |-> << >>, name |-> cur])
                                             /\ pc' = [pc EXCEPT !["clean"] = "E_list"]
                                             /\ UNCHANGED outcome
          /\ UNCHANGED << links, mounts, budget, plan, readDone, bHeld, fbSlot, 
                          fbChanged, seen, removed, topRemoved, across, 
                          wayLink, trashed, mountsMoved, fbExcused, cleanDone, 
                          round, pfd, fdN, fdP, st, tn, id, path, npath, moved, 
                          cur >>

E_unlink == /\ pc["clean"] = "E_unlink"
            /\ LET o == EntryOf(levels[Len(levels)].fd.obj, cur) IN
                 IF o = None
                    THEN /\ pc' = [pc EXCEPT !["clean"] = "E_next"]
                         /\ UNCHANGED << links, outcome, removed, across >>
                    ELSE /\ IF Kind(o) = "dir" \/ Covered(o)
                               THEN /\ outcome' = "failed"
                                    /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                    /\ UNCHANGED << links, removed, across >>
                               ELSE /\ links' = links \ {<<levels[Len(levels)].fd.obj, cur, o>>}
                                    /\ removed' = (removed \cup {o})
                                    /\ across' = (across \/ levels[Len(levels)].fd.mnt # fdP.mnt)
                                    /\ pc' = [pc EXCEPT !["clean"] = "E_next"]
                                    /\ UNCHANGED outcome
            /\ UNCHANGED << mounts, budget, plan, readDone, bHeld, fbSlot, 
                            fbChanged, seen, topRemoved, wayLink, trashed, 
                            mountsMoved, fbExcused, cleanDone, round, pfd, fdN, 
                            fdP, st, tn, id, path, npath, moved, levels, cur >>

E_up == /\ pc["clean"] = "E_up"
        /\ IF Len(levels) = 1
              THEN /\ pc' = [pc EXCEPT !["clean"] = "D_rmdir"]
                   /\ UNCHANGED << links, outcome, removed, across, levels >>
              ELSE /\ LET lvl == levels[Len(levels)] IN
                        LET up == levels[Len(levels) - 1] IN
                          LET o == EntryOf(levels[Len(levels) - 1].fd.obj, levels[Len(levels)].name) IN
                            /\ levels' = SubSeq(levels, 1, Len(levels) - 1)
                            /\ IF o = None
                                  THEN /\ pc' = [pc EXCEPT !["clean"] = "E_next"]
                                       /\ UNCHANGED << links, outcome, removed, 
                                                       across >>
                                  ELSE /\ IF Kind(o) # "dir" \/ Children({o}) # {} \/ Covered(o)
                                             THEN /\ outcome' = "failed"
                                                  /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                                  /\ UNCHANGED << links, 
                                                                  removed, 
                                                                  across >>
                                             ELSE /\ links' = links \ {<<up.fd.obj, lvl.name, o>>}
                                                  /\ removed' = (removed \cup {o})
                                                  /\ across' = (across \/ up.fd.mnt # fdP.mnt)
                                                  /\ pc' = [pc EXCEPT !["clean"] = "E_next"]
                                                  /\ UNCHANGED outcome
        /\ UNCHANGED << mounts, budget, plan, readDone, bHeld, fbSlot, 
                        fbChanged, seen, topRemoved, wayLink, trashed, 
                        mountsMoved, fbExcused, cleanDone, round, pfd, fdN, 
                        fdP, st, tn, id, path, npath, moved, cur >>

D_rmdir == /\ pc["clean"] = "D_rmdir"
           /\ LET o == EntryOf(fdP.obj, "b") IN
                /\ levels' = << >>
                /\ bHeld' = FALSE
                /\ IF o = None
                      THEN /\ outcome' = "changed"
                           /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                           /\ UNCHANGED << links, removed, topRemoved >>
                      ELSE /\ IF Kind(o) # "dir" \/ Children({o}) # {} \/ Covered(o)
                                 THEN /\ outcome' = "failed"
                                      /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
                                      /\ UNCHANGED << links, removed, 
                                                      topRemoved >>
                                 ELSE /\ links' = links \ {<<fdP.obj, "b", o>>}
                                      /\ removed' = (removed \cup {o})
                                      /\ topRemoved' = (topRemoved \cup {o})
                                      /\ outcome' = "deleted"
                                      /\ pc' = [pc EXCEPT !["clean"] = "Finish"]
           /\ UNCHANGED << mounts, budget, plan, readDone, fbSlot, fbChanged, 
                           seen, across, wayLink, trashed, mountsMoved, 
                           fbExcused, cleanDone, round, pfd, fdN, fdP, st, tn, 
                           id, path, npath, moved, cur >>

Finish == /\ pc["clean"] = "Finish"
          /\ cleanDone' = TRUE
          /\ pc' = [pc EXCEPT !["clean"] = "Done"]
          /\ UNCHANGED << links, mounts, budget, plan, outcome, readDone, 
                          bHeld, fbSlot, fbChanged, seen, removed, topRemoved, 
                          across, wayLink, trashed, mountsMoved, fbExcused, 
                          round, pfd, fdN, fdP, st, tn, id, path, npath, moved, 
                          levels, cur >>

Clean == P_read \/ P_table \/ P_walk \/ N_open \/ N_stat \/ N_path
            \/ N_table \/ L_open \/ L_check \/ L_rc_check \/ L_rename
            \/ L_fb_lstat \/ L_fb_rename \/ L_after \/ L_back
            \/ L_back_lstat \/ L_back_rename \/ M_open \/ M_ident
            \/ M_entry \/ M_resolve \/ M_move \/ M_check \/ D_open
            \/ D_check \/ D_unlink \/ D_open_b \/ E_list \/ E_next
            \/ E_stat \/ E_open \/ E_unlink \/ E_up \/ D_rmdir \/ Finish

A_step == /\ pc["adv"] = "A_step"
          /\ IF budget > 0 /\ ~cleanDone
                THEN /\ plan.ident # None
                     /\ \/ /\ \E p \in WDirs:
                                \E n \in Names:
                                  \E q \in ADirs:
                                    \E m \in Names:
                                      /\ /\ <<p, n>> # <<q, m>>
                                         /\ EntryOf(p, n) # None /\ EntryOf(q, m) = None
                                         /\ CanMove(EntryOf(p, n), p, q)
                                      /\ links' = MoveLink(p, n, q, m)
                                      /\ fbChanged' = (fbChanged \/ fbSlot \in {<<p, n>>, <<q, m>>})
                           /\ UNCHANGED mounts
                        \/ /\ \E p \in WDirs:
                                \E n \in Names:
                                  \E q \in WDirs:
                                    \E m \in Names:
                                      /\ /\ <<p, n>> # <<q, m>>
                                         /\ EntryOf(p, n) # None /\ EntryOf(q, m) # None
                                         /\ CanMove(EntryOf(p, n), p, q) /\ CanMove(EntryOf(q, m), q, p)
                                      /\ links' = (links \ {<<p, n, EntryOf(p, n)>>, <<q, m, EntryOf(q, m)>>})
                                                  \cup {<<q, m, EntryOf(p, n)>>, <<p, n, EntryOf(q, m)>>}
                                      /\ fbChanged' = (fbChanged \/ fbSlot \in {<<p, n>>, <<q, m>>})
                           /\ UNCHANGED mounts
                        \/ /\ \E p \in WDirs:
                                \E n \in Names:
                                  /\ /\ EntryOf(p, n) # None /\ ~Covered(EntryOf(p, n))
                                     /\ Children({EntryOf(p, n)}) = {}
                                  /\ links' = links \ {<<p, n, EntryOf(p, n)>>}
                                  /\ fbChanged' = (fbChanged \/ fbSlot = <<p, n>>)
                           /\ UNCHANGED mounts
                        \/ /\ \E at \in AdvMounts:
                                /\ /\ Linked(at) /\ ~Covered(at)
                                   /\ ~\E m \in mounts : m.id = 2
                                /\ mounts' = (mounts \cup {[at |-> at, root |-> "MR", id |-> 2,
                                                            listed |-> TRUE, late |-> readDone,
                                                            missed |-> FALSE]})
                           /\ UNCHANGED <<links, fbChanged>>
                        \/ /\ \E b \in Binds:
                                /\ /\ pc["clean"] \in ActStart
                                   /\ Linked(b) /\ ~Covered(b) /\ ~\E m \in mounts : m.id = 4
                                /\ mounts' = (mounts \cup {[at |-> b, root |-> b, id |-> 4,
                                                            listed |-> TRUE, late |-> readDone,
                                                            missed |-> FALSE]})
                           /\ UNCHANGED <<links, fbChanged>>
                        \/ /\ \E m \in {k \in mounts : k.id \in {2, 4}}:
                                mounts' = mounts \ {m}
                           /\ UNCHANGED <<links, fbChanged>>
                        \/ /\ AdvReuse /\ ~Linked("B") /\ ~bHeld /\ ~Linked("RB")
                           /\ \E p \in ADirs:
                                \E n \in Names:
                                  /\ EntryOf(p, n) = None
                                  /\ links' = (links \cup {<<p, n, "RB">>})
                                  /\ fbChanged' = (fbChanged \/ fbSlot = <<p, n>>)
                           /\ UNCHANGED mounts
                     /\ budget' = budget - 1
                     /\ pc' = [pc EXCEPT !["adv"] = "A_step"]
                ELSE /\ pc' = [pc EXCEPT !["adv"] = "Done"]
                     /\ UNCHANGED << links, mounts, budget, fbChanged >>
          /\ UNCHANGED << plan, outcome, readDone, bHeld, fbSlot, seen, 
                          removed, topRemoved, across, wayLink, trashed, 
                          mountsMoved, fbExcused, cleanDone, round, pfd, fdN, 
                          fdP, st, tn, id, path, npath, moved, levels, cur >>

Adv == A_step

(* Allow infinite stuttering to prevent deadlock on termination. *)
Terminating == /\ \A self \in ProcSet: pc[self] = "Done"
               /\ UNCHANGED vars

Next == Clean \/ Adv
           \/ Terminating

Spec == Init /\ [][Next]_vars

Termination == <>(\A self \in ProcSet: pc[self] = "Done")

\* END TRANSLATION

(***************************************************************************)
(* The properties, each an invariant: it holds in every state TLC reaches. *)
(***************************************************************************)

\* What the documents allow (StatedLimits): an entry that took the item's
\* name and stays in the Trash with an answer that says to look there
\* ("could not be moved back" on Linux, not found where the move put it on
\* macOS), an entry the rename_noreplace fallback renamed over, made at
\* that name between its lstat and its rename, and an entry --permanent
\* removes by the item's name, which took that name after the check.
Reported == StatedLimits /\ outcome \in {"stranded", "unshown"}
Excused == IF StatedLimits THEN fbExcused ELSE {}

\* o took the item's name after clean's last compare of what was there.
TookName(o) == seen # None /\ o # seen

\* What clean moved into the Trash and is there now, but for an entry that
\* was there before clean ran.
InTrash == {o \in trashed : \E l \in links : l[1] = "T" /\ l[3] = o} \ {"Old"}

\* Clean removes at the item's name, and leaves in the Trash, only an entry
\* with the plan's (device, inode).
OnlyPlanned ==
    /\ \A o \in topRemoved : Ident(o) = plan.ident \/ (StatedLimits /\ TookName(o))
    /\ cleanDone => \A o \in InTrash : Ident(o) = plan.ident \/ Reported

\* No entry that fails a compare is moved to the Trash, whatever clean answers
\* and whether or not it moves the entry back: one that is not the plan's
\* moves only when it took the item's name after clean's last compare before
\* the move. macOS, which moves nothing back, is judged once clean has ended,
\* which says the same: what was moved stays in trashed.
MovesOnlyCompared ==
    Platform = "linux" \/ cleanDone =>
        \A o \in trashed : Ident(o) = plan.ident \/ TookName(o)

\* Nothing else is removed: none of the user's other entries, the Trash's
\* or a volume's, and a move to the Trash removes nothing.
RemovesOnlyInside ==
    /\ (removed \ Excused) \cap Protected = {}
    /\ Method = "trash" => removed \subseteq Excused

\* --permanent never removes an entry of a folder it reached through a mount.
NeverAcross == ~across

\* The act reaches the item's folder from "/" without following a link.
NoLinkFollowed == ~wayLink

\* A move to the Trash takes no mounted volume with it, but one mounted
\* after the act read the mount table, or one that read missed.
NoMountTrashed == \A m \in mountsMoved : StatedLimits /\ (m.late \/ m.missed)

\* NoMountTrashed for limits/mount-missed.cfg, which shows the second of the
\* two: a volume mounted after the read, which limits/mount-late.cfg shows
\* with fewer steps, stays allowed.
NoMountMissed == \A m \in mountsMoved : m.late \/ (StatedLimits /\ m.missed)

\* An item refused, gone or replaced is left where it is, but where the
\* answer says to look in the Trash.
LeftWhereItIs ==
    cleanDone /\ outcome \notin {"trashed", "deleted"} /\ ~Reported =>
        /\ \A o \in InTrash : Ident(o) # plan.ident
        /\ topRemoved = {}

TypeOK ==
    /\ budget \in 0 .. Budget
    /\ outcome \in {"running", "planfailed", "planrefused", "changed", "refused",
                    "failed", "stranded", "unshown", "trashed", "deleted"}
    /\ readDone \in BOOLEAN /\ across \in BOOLEAN /\ wayLink \in BOOLEAN
=============================================================================
