### Added

- A cache rule says where its markers are looked for: `markers_in = "parent"` (the default) or `"ancestors"`, in `caches.toml` and in a `[caches] extra` table (docs/rules.md). Given to an `under` or `cachedir_tag` rule, it is an error naming the line.

### Changed

- `target`, `venv`, `build`, `Pods` and `vendor` are caches only beside their marker (`Cargo.toml`, a Python project file, a gradle build script or `CMakeLists.txt`, `Podfile`, `composer.json`), where their tools put them and where `scan --exclude-caches` looks. A folder of one of those names deeper in the project is no longer reported by `caches`, nor given a `regenerable_by` by `explain` or by `clean`'s plan. `node_modules`, `__pycache__`, `.venv`, `.gradle` and the other tools' directories are still found anywhere below their marker.
- A `[caches] extra` rule without `markers_in` looks for its markers in the directory's parent only; one that relied on a marker further up says `markers_in = "ancestors"`.
- `caches --by-project` gives a project that lies above the path the newest modification time under the path, its sources included, where it gave its caches' alone.

### Fixed

- `caches`, `explain` and `clean`'s plan took a project's own source folders that share a cache's name for caches its tool regenerates: the `cc` crate's `src/target` modules (`cargo build`), Laravel's `resources/views/vendor`, `lang/vendor` and `public/vendor` (`composer install`), a Java package named `build` (`gradle build`), a CMake project's `scripts/build` (`cmake --build`).
- `caches --scan ID` of a scan saved with `--exclude-caches` answered no caches, with no warning. It is now refused with `usage` (exit 2), as `caches --exclude-caches` is.
