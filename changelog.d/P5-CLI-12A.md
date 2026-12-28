### Fixed

- An exported but empty `DUSCOPE_INDEX_DIR`, `DUSCOPE_THREADS` or `DUSCOPE_THEME` is unset, as every other `DUSCOPE_` variable is. With `DUSCOPE_INDEX_DIR=`, every verb failed with `usage` (exit 2), `mcp --roots` too. With `DUSCOPE_THREADS=`, the configuration's `threads` was passed over. With `DUSCOPE_THEME=`, scan's map failed and the configuration's `theme` was passed over. A value `DUSCOPE_THREADS` cannot take is now refused by its name.
- An error in the configuration file is reported as the flags and the environment ask, whichever key it is in. With `format = "json"` in the file, a bad value in another key was a JSON envelope on stdout, while a file that could not be parsed was a line on stderr.
- A configured `limit` above 100 names the file and line where a list verb refuses it (`config.toml:2: [defaults] limit: 500 is more than the 100 rows a list returns`). Before, the error named `--limit`, which nobody typed.
- A relative `HOME` names no directory, as a relative `XDG_CONFIG_HOME` or `XDG_CACHE_HOME` already did not. duscope used to read the configuration file, and keep saved scans, under the working directory.
- `--min-size .` and `--min-size .K` are refused: a size needs a digit. They used to read as 0.
- `--config ""` is refused, naming the flag. It used to fail as a file that cannot be read.
- Of two `DUSCOPE_LOG` or `RUST_LOG` directives for one target, the last wins, as in env_logger. The first used to win.
