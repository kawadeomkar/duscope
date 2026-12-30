### Fixed

- An exported but empty `DUSCOPE_INDEX_DIR`, `DUSCOPE_THREADS` or `DUSCOPE_THEME` is unset, as every other `DUSCOPE_` variable is. With `DUSCOPE_INDEX_DIR=`, every verb failed with `usage` (exit 2), `mcp --roots` too. With `DUSCOPE_THREADS=`, the configuration's `threads` was passed over. With `DUSCOPE_THEME=`, scan's map failed and the configuration's `theme` was passed over. A value `DUSCOPE_THREADS` or `DUSCOPE_THEME` cannot take is now refused by its name, not as a flag nobody typed.
- An error in the configuration file's `[defaults]` or `[caches] extra`, or a file that cannot be parsed, is reported as the flags and the environment ask. With `format = "json"` in the file, a bad value in another key was a JSON envelope on stdout, while a file that could not be parsed was a line on stderr.
- A configured `limit` above 100, or a `theme` that is neither a pack nor a theme file, names the file and line where a verb refuses it (`config.toml:2: [defaults] limit: 500 is more than the 100 rows a list returns`). Before, the error named `--limit` or `--theme`, which nobody typed.
- `render` refuses a misspelt or unreadable `DUSCOPE_THEME` or configured `theme`, as `scan` does. It used to draw in Mocha and say nothing. A pack without colours of its own (`terminal-native`, `no-color`) is still passed over there.
- A configured `theme` with no `/` that is not a pack's name, such as `mine.toml`, is the file beside config.toml. It used to be read from the working directory.
- A relative `HOME` names no directory, as a relative `XDG_CONFIG_HOME` or `XDG_CACHE_HOME` already did not. duscope used to read the configuration file, and keep saved scans, under the working directory.
- `--min-size .` and `--min-size .K` are refused: a size needs a digit. They used to read as 0.
- `--config ""` is refused, naming the flag. It used to fail as a file that cannot be read.
- Of two `DUSCOPE_LOG` or `RUST_LOG` directives for one target, the last wins, as in env_logger. The first used to win.
