### Added

- `clean`, the viewer's `D` and `duscope_delete` move and delete neither the home nor the index directory, but for what docs/limits.md names: an item that is the home (`HOME`), holds it, by its own name or by a bind mount's, or holds a symbolic link on the way to it is refused with the reason `home`, and so, with the reason `index_dir`, is one of the index directory, or one in it, for the index directory the command uses, the default one and the one the plan's saved scan is in. A home or index directory that cannot be read fails the plan, and the error says what to set. `clean ~ --permanent --yes` under a saved scan of `/home` or `/Users` deleted the home, and `duscope_delete` under `--roots ~` could move the saved scans and the key of the handles to the Trash. So a folder that holds the default index directory (`~/.cache`, `~/Library/Caches`) is refused too.
- `clean` warns when its plan acts on the working directory, or on a folder that holds it (`working_dir_in_plan`): the shell that ran it would be left in a folder that is in the Trash or gone. The exit status is what it was.

### Changed

- `clean --skip-refused` whose every item is refused fails with `refused_path`, exit 1, where it exited 0 having moved nothing.

### Fixed

- What was typed or pasted at a terminal before `clean` asked its question is discarded, however long it is, where a `yes` already waiting there answered a plan not yet shown; and, on a terminal in its usual line mode, a `yes` with another line right behind it is a paste, not an answer.
- One file named to `clean` by two paths is one item (`usage`), as one folder was: on a volume that compares names without case, `f` and `F` were planned as two, and the file's bytes counted twice. Two hard links of a file are still two items, whose bytes count once; two in one folder whose names differ in case or Unicode form alone are taken for one.
- An item under a folder this user cannot search is `permission_denied` (exit 4) where no saved scan holds it, and where a symbolic link lies above that folder, as it was otherwise: it answered `scan_not_found`, or `path_changed` with `--scan`.
- `clean` fails with `index_corrupt` where it cannot read the saved scan's flags of an item, which may say that it is a firmlink or a mount point; it took the item for neither.
- A `--from` handle that expires later than one made now would, by more than a minute, is `handle_invalid`: signed by a clock ahead of this one, it held for as long as that clock was ahead.
- `duscope agent`'s briefing says what `clean` checks of a handle, the device, the inode and that nothing changed since the scan, and that it does not compare the size the handle holds.
