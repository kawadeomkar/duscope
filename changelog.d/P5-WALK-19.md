### Added

- The skip reason `later_link`: on macOS, a later link of a folder with more than one hard link, which the scan lists without entering. `clean`'s refusal reason `hard_linked_folder`: an item that is, or holds, a folder with more than one hard link.

### Fixed

- A folder with more than one hard link, as Time Machine makes on an HFS+ disk, is counted once: a scan reads it through its first link in the scan's order and lists every other link as an empty folder, where it read and counted the folder at every link. Without `--follow-symlinks`, which link is read, and every total, are the same on every run and at every thread count.
- An HFS+ folder counts 0 bytes on disk, as `stat` and `du` give it, where a scan with `--no-clones` counted 4 KiB or more for each, and so did the walk with which `clean` measures an item, so that `clean` took an HFS+ folder for changed since the scan.
- `clean` refuses an item that is, or holds, a folder with more than one hard link, for the Trash and for `--permanent`: moving one link frees nothing, and `--permanent` would have emptied the folder under every link.
