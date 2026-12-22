### Fixed

- `export --format csv`, `ndjson` and `qdirstat` build each row's path in one buffer, cut back on the way up the tree, where 0.4.0 held the whole path of every directory open above the row, so that what an export held grew with the square of the tree's depth: a chain of 2,000 directories of 200-byte names, a saved scan of 1.1 MB, took 440 MiB to export on macOS, and now takes 13 MiB; a chain of 20,000, its deepest path 4 MB, takes 24 MiB. What the export writes is the same.
