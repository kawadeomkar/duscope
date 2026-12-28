#!/usr/bin/python3 -I
"""rmtree.py ROOT: remove a run root made by env.sh new, however deep, without following a link.

It refuses any directory that is not a run root: an absolute path named verify-duscope.XXXXXX
that holds env.sh's marker file. It walks down by changing into one directory at a time (opened
with O_NOFOLLOW), so a chain deeper than PATH_MAX goes as a shallow one does and only one
descriptor is open at once; it gives a directory the test took the modes of (0o000, 0o500) its
owner's rwx back before it enters it; it never descends into another device (a mount), which it
leaves in place and names. Prints the deepest level it went to; exits 1 if anything is left.
"""
import os
import re
import stat
import sys

MARKER = ".verify-duscope-run"


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: rmtree.py ROOT")
    top = sys.argv[1]
    if not os.path.isabs(top):
        sys.exit(f"rmtree.py: the run root must be absolute: {top}")
    top = os.path.realpath(top)
    if not re.fullmatch(r"verify-duscope\.[A-Za-z0-9]{6,}", os.path.basename(top)):
        sys.exit(f"rmtree.py: not a run root (verify-duscope.XXXXXX): {top}")
    if not os.path.lexists(top):
        print(f"rmtree.py: {top} is already gone")
        return
    if not os.path.isfile(os.path.join(top, MARKER)):
        sys.exit(f"rmtree.py: {top} holds no {MARKER}: not made by env.sh new")
    dev = os.lstat(top).st_dev
    back = os.open("/", os.O_RDONLY | os.O_DIRECTORY)
    names = []
    left = []
    stuck = set()  # (dev, ino) of the directories a mount keeps
    deepest = 0

    def enter(name):
        st = os.lstat(name)
        if st.st_mode & 0o700 != 0o700:
            os.chmod(name, stat.S_IMODE(st.st_mode) | 0o700)
        fd = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fchdir(fd)
        finally:
            os.close(fd)
        names.append(name)

    try:
        os.chdir(os.path.dirname(top))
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
            for n in rest:
                os.unlink(n)
            name = names.pop()
            here = os.lstat(b".")
            os.chdir(b"..")
            try:
                os.rmdir(name)
            except OSError:
                if not left:
                    raise
                stuck.add((here.st_dev, here.st_ino))
    finally:
        os.fchdir(back)
        os.close(back)
    if left:
        print(f"rmtree.py: left in place, on another device (a mount): {left}", file=sys.stderr)
        sys.exit(1)
    print(f"rmtree.py: removed {top} ({deepest} levels deep at most)")
    sys.exit(1 if os.path.lexists(top) else 0)


if __name__ == "__main__":
    main()
