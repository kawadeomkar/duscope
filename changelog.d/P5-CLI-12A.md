### Fixed

- A relative `HOME` names no directory, as a relative `XDG_CONFIG_HOME` or `XDG_CACHE_HOME` already did not. duscope used to read the configuration file, and keep saved scans, under the working directory.
- `--min-size .` and `--min-size .K` are refused: a size needs a digit. They used to read as 0.
- `--config ""` is refused, naming the flag. It used to fail as a file that cannot be read.
- Of two `DUSCOPE_LOG` or `RUST_LOG` directives for one target, the last wins, as in env_logger. The first used to win.
