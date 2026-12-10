### Fixed

- `query --sql` and `duscope_query` answer `sql_timeout` by the statement's deadline, or a quarter of a second after it, whatever the statement is doing. SQLite cannot stop one function's call, so a single `ltrim` or `instr` of long text could run for seconds or minutes past it, and over MCP every later call waited.
- Under `duscope mcp`, a statement can still run on after its answer for several minutes, about seven on a recent Mac and more on slower hardware, and no later call's verb runs until it has ended, since they share SQLite's memory limit: each call waits for it within its own deadline, and one still waiting then, even a scan, is answered `deadline_exceeded`, saying it did not run.
- Any number of statements in one `--sql` is refused with `sql_denied`, as two are. Several thousand of them ended `duscope mcp`.
- Past `duscope_query`'s deadline, the `deadline_exceeded` error's hint no longer says that no deadline applies to `duscope query` in a terminal, where `--timeout` gives a statement up to 60 seconds.
