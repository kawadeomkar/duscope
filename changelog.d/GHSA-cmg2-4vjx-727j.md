### Security

- `duscope mcp` checked a tool call's path against `--roots` and then let the verb resolve the path again, choose its saved scan without regard to the roots, and read the tree by path, so a tree changed while a call ran could make a reply describe files outside the roots. A verb run for a tool call now reads the path as the server resolved it, only the saved scans the roots show, and the tree through descriptors, failing with `path_changed` where the path changed. (GHSA-cmg2-4vjx-727j)
- A tool call's scan holds its root open and walks that directory, reading its volumes through descriptors, and `duscope_delete`'s plan reads, holds and walks each item the same way, so a directory on the way swapped for a link during the call can no longer put another tree's figures under a path within the roots. (GHSA-cmg2-4vjx-727j)

### Changed

- macOS 11 (Big Sur) is now the oldest macOS duscope runs on, on Intel as on Apple silicon.
- `duscope_delete` through `duscope mcp` refuses a plan that names a directory it may search but not list (`permission_denied`), or more directories than its share of the descriptor limit holds (`io_error`).

### Fixed

- `explain --clones` on a directory read a damaged saved scan's file row whose name is longer than 1 KiB, or that lies out of the order scans are written in; it now refuses such a scan with `index_corrupt` (exit 5).
