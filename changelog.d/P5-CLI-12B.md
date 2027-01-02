### Removed

- `mcp --log-level`: `-q`, `-v` and `--debug` set the server's log, as every verb's, and `DUSCOPE_LOG` or `RUST_LOG` without them. A client registered with the flag must drop it, or the server does not start (exit 2). In place of `--log-level warn` under a `RUST_LOG` meant for other programs, set `DUSCOPE_LOG=warn`.
