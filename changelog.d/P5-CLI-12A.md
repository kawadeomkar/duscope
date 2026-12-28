### Fixed

- An exported but empty `DUSCOPE_INDEX_DIR`, `DUSCOPE_THREADS` or `DUSCOPE_THEME` is unset, as every other `DUSCOPE_` variable is. With `DUSCOPE_INDEX_DIR=`, every verb failed with `usage` (exit 2), `mcp --roots` too. With `DUSCOPE_THREADS=`, the configuration's `threads` was passed over. With `DUSCOPE_THEME=`, scan's map failed and the configuration's `theme` was passed over. A value `DUSCOPE_THREADS` cannot take is now refused by its name.
- A relative `HOME` names no directory, as a relative `XDG_CONFIG_HOME` or `XDG_CACHE_HOME` already did not. duscope used to read the configuration file, and keep saved scans, under the working directory.
- `--min-size .` and `--min-size .K` are refused: a size needs a digit. They used to read as 0.
- `--config ""` is refused, naming the flag. It used to fail as a file that cannot be read.
- Of two `DUSCOPE_LOG` or `RUST_LOG` directives for one target, the last wins, as in env_logger. The first used to win.
