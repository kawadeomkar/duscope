### Fixed

- A scan's worker threads now always see the work queued as they go idle, where a compiler or processor could have let every worker miss the scan's first directory, and the scan then waited until Ctrl-C.
- A scan of a tree with more than 4,294,967,295 directories, more than duscope can number, now fails with its error, where it could report success with a directory's entries missing.
