### Changed

- `scans --check` now also holds each directory's stored totals (`cum_apparent`, `cum_allocated`, `cum_du_compatible`), counts, newest time and depth to the rows of its subtree, `type_stats` to the files, each file's kind and extension to the ones a scan writes, every name below the root to a name a directory lists, and each hard-link and clone group's first id to its members. A saved scan edited after its save, or written wrong, fails `index_corrupt` (exit 5) at the first row that breaks one of them, where it passed. A directory the excludes kept the scan out of counts nothing in those totals, or its own size in a scan v0.4.0 or an earlier release saved, the same way throughout a file.
- `import` saves a root its file gives with `.` or `..` components, or relative, as an absolute path without them, as a scan saves its root.

### Fixed

- A saved scan whose directory's `last_id` took in its later siblings had `top --files DIR`, `by-type DIR`, `summary DIR` and `explain DIR` answer with those siblings' files as the directory's, under paths that do not exist. A verb that reads the ids of a directory below the root as one range now holds that directory's rows to the index's layout first, and fails `index_corrupt`, exit 5. So does a verb that builds the path of an entry its parent's ids do not place, as `tree` already did.
- A `files` row of kind `dir` is refused (`index_corrupt`), where `top --files` listed it as a directory.
- A name read from a saved scan that would name another entry joined to a path (empty, `.`, `..`, or holding a `/`) is refused, where paths built from it named other entries than the rows describe; so is a saved scan whose root is not absolute or holds a NUL or a `.` or `..` component. `scans --check` refuses a name holding a NUL too.
- `clean` holds the totals of a directory it prices from the saved scan to that directory's rows, which it compares with the tree: a scan whose rows match the tree but whose stored total was lowered no longer prices the directory at that figure, `exact`.
- A tree of sparse files whose sizes add up past 2^64 − 1 no longer panics a debug build's save, and its `type_stats` saturates at 2^64 − 1 as the directories' totals do, where it wrapped. `by-type` over a scan whose sizes add up past 2^63 − 1 now counts them as the scan did, where it read such a sum as 0.
- `docs/index-format.md` says that sizes and totals past 2^63 − 1 are stored with the signed bits, as `dev` and `ino` are, and that a hard-linked inode that is also a clone member is charged at its clone group's first member.
