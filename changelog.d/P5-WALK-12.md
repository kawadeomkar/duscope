### Changed

- On macOS, an incremental `rescan` run as root reads again the directory of each file any user's process holds open for writing below the root, where it took only root's own processes into account. Run by an ordinary user it still reads only that user's processes.

### Fixed

- On macOS, an incremental `rescan` reads again the directory of a file held open for writing at a path longer than 1,023 bytes. The kernel's record of such a file holds only the last part of its path, so the file was not seen and kept the size of the saved scan; duscope now asks the volume for the file's path by its inode, which gives paths of up to 4,095 bytes.
