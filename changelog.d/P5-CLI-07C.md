### Changed

- With no index directory (`--index-dir`, `DUSCOPE_INDEX_DIR` and the configuration name none, and neither `HOME` nor `XDG_CACHE_HOME` is an absolute path), a command that needs one is `usage`, exit 2, before it walks or reads anything, with a hint naming `--index-dir`: `scans`; `mcp`; `rescan`; `diff` with `latest` or an id prefix; `clean`, for its `--from` handles, and for its plan unless `--scan` names an index file `--trust` names; `explain --errors` with `latest` or an id prefix; `--scan` with an id prefix or `latest`; `--no-scan` without `--scan`; `scan --save`, `scan -i --save` and `import`. Before, most of these were `scan_not_found`, exit 3; `import` was `index_write_failed`, exit 1, `clean --from` was `handle_invalid`, exit 1, and `--scan latest` (`view latest` too) scanned as if it were not given. `scans` and `mcp` were `usage` already; only their message and hint change, to the ones above. docs/troubleshooting.md lists the commands that need an index directory and those that need none.

### Fixed

- `scan --save` and `scan -i --save` with no index directory refuse before the scan. They used to scan first and then fail `index_write_failed`; `scan --save` had printed the result by then, whose scan id named no file.
- `diff` of two index files `--trust` names no longer needs an index directory.
