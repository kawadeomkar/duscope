### Fixed

- On Linux 5.4 to 5.7, a filesystem mounted during a scan below a folder the scan had not listed yet was read as part of the mount around it: entered under `-x`, never classed (a network or kernel filesystem was read without `--include-network`), without a row in `scan.volumes`, and its top folder flagged `subvolume`. It is now met as the mount it is, as from Linux 5.8.

### Added

- `docs/limits.md` names the oldest Linux duscope supports, 5.10, and what 5.4 to 5.7 lack.
