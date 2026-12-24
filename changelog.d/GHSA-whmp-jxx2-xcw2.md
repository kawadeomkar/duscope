### Security

- A scan, a `rescan` or `clean`'s plan could read a directory other than the one it listed when the tree changed during the walk; every walk now reads only the directories it listed: one with the device and inode numbers its listing gave, reached with no symbolic link followed, and on filesystems whose inode numbers are not stable (FAT, exFAT, FUSE, overlays without xino, CIFS without the server's numbers) one on the device listed that its name still leads to. A scan from a shell holds the root it resolved (`path_changed` where a symbolic link took its place), and a listed name that is not one path component is skipped with a warning. (GHSA-whmp-jxx2-xcw2)

### Fixed

- On Linux and macOS, a directory that opening mounts with no mark its listing can see (a name on an autofs mount, such as `/net`'s or `auto_home`'s on macOS; on Linux a snapshot in a ZFS dataset's `.zfs/snapshot`) was read also where the scan does not enter such a mount. It is now read only where the scan enters such a mount (an autofs share with `--include-network` without `-x`, a snapshot without `-x`); elsewhere it counts as vanished (`vanished`).
