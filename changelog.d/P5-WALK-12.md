### Fixed

- On macOS, an incremental `rescan` reads again the directory of a file held open for writing at a path longer than 1,023 bytes. The kernel's record of such a file holds only the last part of its path, so the file was not seen and kept the size of the saved scan; duscope now asks the volume for the file's path by its inode, which gives paths of up to 4,095 bytes.
