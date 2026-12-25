### Fixed

- A second scan in one process, such as a rescan in the viewer (`r`) or a `rescan` that falls back to a full scan, could hang before its walk began; and a scan could leave its Ctrl-C watcher thread behind, which could take a Ctrl-C meant for the scan under way. A process now has one Ctrl-C watcher, started by its first scan: a Ctrl-C reaches the scan under way, never an earlier one, and a scan leaves no thread behind.
