#!/usr/bin/python3 -I
"""rmtree.py ROOT: remove a run root, however deep, without following a link.

It takes only what `env.sh root` takes for a run root: an absolute path named verify-duscope.XXXXXX
right in env.sh's temporary directory, whose marker file names it. Before it removes anything:
- it lists the system's mounts (Linux: /proc/self/mountinfo; macOS: mount(8)) and refuses the root
  if any mount point lies at or under it, or if the list cannot be read;
- it reads the run's Trash (ROOT/xdg/data/Trash, where a debug build on Linux moves items) and
  refuses the root if an item there came from outside the run's tree, by its .trashinfo's Path
  as written or with its directory resolved now, or if an info file cannot be read: removing the
  root would delete what was moved in from outside.
It walks down by changing into one directory at a time (opened with O_NOFOLLOW), so a chain deeper
than PATH_MAX goes as a shallow one does and only one descriptor is open at once. It gives a
directory the test took the modes of (0o000, 0o500) its owner's rwx back through that descriptor,
or, when the directory cannot be opened at all, without following a link. It never enters a
directory of another device, should a mount appear during the walk, and after each climb back up
it checks it stands in the directory it came down from (device and inode), and stops if not: a
directory moved out of the root during the walk is not followed. The marker goes last, just before
the root itself: a removal refused or stopped part way leaves the marker, so it can run again once
the cause is gone. Prints the deepest level it went to; exits 2 when it refuses, 1 when anything
is left.
"""
import os
import re
import stat
import subprocess
import sys
from urllib.parse import unquote_to_bytes

HERE = os.path.dirname(os.path.realpath(__file__))
ENV_SH = os.path.join(HERE, "env.sh")
MARKER = b".verify-duscope-run"


def refuse(why):
    print(f"rmtree.py: refused: {why}", file=sys.stderr)
    sys.exit(2)


def mount_points():
    """Every mount point of the system, as bytes, as the kernel lists them."""
    if sys.platform.startswith("linux"):
        with open("/proc/self/mountinfo", "rb") as f:
            for line in f:
                # Field 5 is the mount point, with space, tab, newline and backslash in octal.
                point = line.split(b" ")[4]
                yield re.sub(rb"\\([0-7]{3})", lambda m: bytes([int(m.group(1), 8)]), point)
    else:
        out = subprocess.run(["/sbin/mount"], stdout=subprocess.PIPE, check=True).stdout
        for line in out.splitlines():
            # "DEVICE on POINT (TYPE, OPTIONS)"
            _, on, rest = line.partition(b" on ")
            point, paren, _ = rest.rpartition(b" (")
            if not on or not paren:
                raise OSError(f"a line of mount(8) not understood: {line!r}")
            yield point


def mounts_at_or_under(top):
    """The mount points that lie at TOP (resolved) or under it. On macOS TOP is also taken without
    its /private, as /var and /tmp name it; a mount point itself is never looked up, as a stale
    network mount would hang the lookup."""
    forms = [os.fsencode(top)]
    if sys.platform == "darwin" and top.startswith("/private/"):
        forms.append(os.fsencode(top[len("/private"):]))
    return sorted({os.fsdecode(p) for p in mount_points()
                   if any(p == f or p.startswith(f + b"/") for f in forms)})


def inside(path, tree):
    """Whether absolute PATH lies inside TREE as written and with its directory resolved now."""
    if not os.path.isabs(path):
        return False
    resolved = os.path.join(os.path.realpath(os.path.dirname(path)), os.path.basename(path))
    return all(p.startswith(tree + os.sep) for p in (os.path.normpath(path), resolved))


def trashed_from_outside(top):
    """The items of the run's Trash whose .trashinfo says they came from outside the run's tree,
    or cannot be read; an info file whose item is gone does not count."""
    trash = os.path.join(top, "xdg", "data", "Trash")
    tree = os.path.join(top, "work", "tree")
    try:
        names = sorted(os.listdir(os.path.join(trash, "info")))
    except FileNotFoundError:
        return []
    found = []
    for name in names:
        if not name.endswith(".trashinfo"):
            continue
        if not os.path.lexists(os.path.join(trash, "files", name[:-len(".trashinfo")])):
            continue
        try:
            fd = os.open(os.path.join(trash, "info", name), os.O_RDONLY | os.O_NOFOLLOW)
            with os.fdopen(fd, "rb") as f:
                lines = f.read(1 << 16).splitlines()
        except OSError as e:
            found.append(f"{name} (unreadable: {e})")
            continue
        paths = [line[len(b"Path="):] for line in lines if line.startswith(b"Path=")]
        if len(paths) != 1:
            found.append(f"{name} (no single Path= line)")
            continue
        path = os.fsdecode(unquote_to_bytes(paths[0]))
        if not inside(path, tree):
            found.append(path)
    return found


def owner_rwx(name):
    """Gives directory NAME, which cannot be opened, its owner's rwx without following a link."""
    if os.chmod in os.supports_follow_symlinks:
        st = os.lstat(name)
        if not stat.S_ISDIR(st.st_mode):
            raise NotADirectoryError(f"{os.fsdecode(name)} is no longer a directory")
        os.chmod(name, stat.S_IMODE(st.st_mode) | 0o700, follow_symlinks=False)
        return
    # Linux: an O_PATH descriptor holds the directory itself (O_NOFOLLOW and O_DIRECTORY refuse a
    # link), and /proc/self/fd/N names it.
    fd = os.open(name, os.O_PATH | os.O_NOFOLLOW | os.O_DIRECTORY)
    try:
        os.chmod(f"/proc/self/fd/{fd}", stat.S_IMODE(os.fstat(fd).st_mode) | 0o700)
    finally:
        os.close(fd)


class Moved(Exception):
    """The walk climbed into a directory it did not come down from."""


def main():
    if len(sys.argv) != 2:
        print("usage: rmtree.py ROOT", file=sys.stderr)
        sys.exit(2)
    top = sys.argv[1]
    if not os.path.isabs(top):
        refuse(f"the run root must be absolute: {top}")
    if not os.path.lexists(top):
        print(f"rmtree.py: {top} is already gone")
        return
    p = subprocess.run([ENV_SH, "root", top], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    if p.returncode != 0:
        refuse(os.fsdecode(p.stderr).strip() or f"{top} is not a run root")
    top = os.fsdecode(p.stdout.rstrip(b"\n"))
    if top != os.path.realpath(top) or not re.fullmatch(r"verify-duscope\.[A-Za-z0-9]{6,}",
                                                         os.path.basename(top)):
        refuse(f"not a run root (verify-duscope.XXXXXX, resolved): {top}")
    try:
        mounts = mounts_at_or_under(top)
    except (OSError, subprocess.CalledProcessError, IndexError) as e:
        refuse(f"cannot list the mounts, so cannot tell none lies under {top}: {e}")
    if mounts:
        refuse(f"a mount lies at or under {top}: {', '.join(mounts)}; nothing removed: unmount it, "
               "then run cleanup.sh again")
    try:
        outside = trashed_from_outside(top)
    except OSError as e:
        refuse(f"cannot read the run's Trash, so cannot tell nothing in it came from outside: {e}")
    if outside:
        refuse(f"the run's Trash ({top}/xdg/data/Trash) holds what was moved there from outside the "
               f"run's tree: {', '.join(outside)}; nothing removed: put each item back where its "
               ".trashinfo says it came from, then run cleanup.sh again")

    dev = os.lstat(top).st_dev
    back = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
    names = []
    ids = []  # (dev, ino) of the directory above the root, then of each directory entered
    left = []
    stuck = set()  # (dev, ino) of the directories a mount keeps
    deepest = 0
    stopped = None

    def enter(name):
        flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
        try:
            fd = os.open(name, flags)
        except PermissionError:
            owner_rwx(name)
            fd = os.open(name, flags)
        try:
            st = os.fstat(fd)
            if st.st_mode & 0o700 != 0o700:
                os.fchmod(fd, stat.S_IMODE(st.st_mode) | 0o700)
            os.fchdir(fd)
        finally:
            os.close(fd)
        names.append(name)
        ids.append((st.st_dev, st.st_ino))

    try:
        os.chdir(os.path.dirname(top))
        here = os.lstat(b".")
        ids.append((here.st_dev, here.st_ino))
        enter(os.fsencode(os.path.basename(top)))
        while names:
            deepest = max(deepest, len(names))
            sub = None
            rest = []
            with os.scandir(b".") as it:
                for e in it:
                    st = e.stat(follow_symlinks=False)
                    if stat.S_ISDIR(st.st_mode):
                        if st.st_dev != dev:
                            left.append(os.path.join(os.getcwd(), os.fsdecode(e.name)))
                            stuck.add((st.st_dev, st.st_ino))
                        if (st.st_dev, st.st_ino) in stuck:
                            continue
                        sub = e.name
                        break
                    rest.append(e.name)
            if sub is not None:
                enter(sub)
                continue
            at_top = len(names) == 1
            for n in rest:
                if not (at_top and n == MARKER):
                    os.unlink(n)
            if at_top:
                if left:
                    break  # the root stays, and its marker with it
                os.unlink(MARKER)
            name = names.pop()
            ids.pop()
            here = os.lstat(b".")
            os.chdir(b"..")
            up = os.lstat(b".")
            if (up.st_dev, up.st_ino) != ids[-1]:
                names.append(name)
                raise Moved(f"climbing out of {os.fsdecode(name)} led into a directory the walk "
                            "did not come down from: something moved it during the walk")
            try:
                os.rmdir(name)
            except OSError:
                if not left:
                    raise
                stuck.add((here.st_dev, here.st_ino))
    except (OSError, Moved) as e:
        stopped = f"{e} (in {os.fsdecode(b'/'.join(names))} under {os.path.dirname(top)})"
    finally:
        os.fchdir(back)
        os.close(back)
    if left:
        print(f"rmtree.py: left in place, on another device (a mount): {left}", file=sys.stderr)
    if stopped:
        print(f"rmtree.py: stopped: {stopped}", file=sys.stderr)
    if left or stopped or os.path.lexists(top):
        print(f"rmtree.py: {top} is left{' with its marker' if os.path.lexists(os.path.join(top, os.fsdecode(MARKER))) else ''}",
              file=sys.stderr)
        sys.exit(1)
    print(f"rmtree.py: removed {top} ({deepest} levels deep at most)")


if __name__ == "__main__":
    main()
