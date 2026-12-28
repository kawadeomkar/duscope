### Fixed

- A relative `HOME` names no directory, as a relative `XDG_CONFIG_HOME` or `XDG_CACHE_HOME` already did not. duscope used to read the configuration file, and keep saved scans, under the working directory.
