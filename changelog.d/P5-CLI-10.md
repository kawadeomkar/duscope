### Fixed

- A list verb, or `scan --reuse`, given `--exclude-from` or `--ignore-from` answered from a saved scan taken with the same flag after the file it names had been edited, replaced or removed, with totals for the patterns the file held then and no word of it. A saved scan now answers only while each file of patterns its options name is the one it read, unchanged (its device, inode and status-change time, which a rescan already checked), and the verb scans the tree afresh otherwise.
