### Fixed

- On Linux, a scan of a very deep tree no longer takes time that grows with the square of its depth. Its test of each folder for a bind mount of a folder above it compared the folder with every folder above; it now compares it one by one with those nearest the root and finds a deeper one by its device, inode and depth, so a chain of folders takes time in proportion to its depth, as `du -s` does. Under `--follow-symlinks`, a link to a folder above it is found the same way.
