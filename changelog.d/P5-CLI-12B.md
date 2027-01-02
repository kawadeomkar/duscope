### Removed

- `mcp --log-level`: `-q`, `-v` and `--debug` set the server's log, as every verb's, and `DUSCOPE_LOG` or `RUST_LOG` without them. A client registered with the flag must drop it, or the server does not start (exit 2). In place of `--log-level warn` under a `RUST_LOG` meant for other programs, set `DUSCOPE_LOG=warn`.

### Fixed

- `view` and `scan -i` with `--exclude-caches` read the configuration's `[caches] extra` table once. They read it again for the viewer, whose rules could then differ from the scan's.
- A file given to `scan` that is removed or replaced by a directory as the scan starts is reported as that. The error said that a symbolic link stood in its place.
- `mcp` answers a command line it cannot take on stderr, whatever the environment. In an agent's, the error went to stdout, which is the protocol's.
