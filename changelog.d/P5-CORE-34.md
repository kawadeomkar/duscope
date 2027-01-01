### Changed

- `partial_read` counts the entries a scan listed and could not examine (a folder closed to search whose listing it read, a link it could not follow) beside the directories it could not read, and its message names each kind: `3 entries could not be examined; the totals are a lower bound`. `--strict`, and the MCP tools' `strict`, fail with `permission_denied` (exit 4) on either kind, where an entry the scan could not examine passed; the error's message names them as the warning does.
- On macOS, the command line's Full Disk Access hint names the command that reads the folders again once access is granted, where it said to run the scan again: `duscope rescan --full --scan ID PATH` after a saved scan, which takes that scan again with its options (with `--index-dir DIR` where the scan is in another index directory than a command without the flag reads), where an incremental rescan would keep the folders it could not read; and `duscope scan --save PATH` after a scan not saved or an import. A saved scan's `partial_read` gives the same hint when `~/Library/Mail` or `~/Library/Safari` is among the directories it could not read, by either of their paths.

### Fixed

- The `next` hints named a scan saved in the index directory the configuration's `index_dir` names with `--index-dir`, which a command without the flag reads already; they now leave the flag out, as they do for `DUSCOPE_INDEX_DIR`.
