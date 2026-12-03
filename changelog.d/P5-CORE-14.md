### Fixed

- `query --sql` and `duscope_query` answer `sql_timeout` by the statement's deadline, or a quarter of a second after it, whatever the statement is doing. SQLite looks at the deadline between rows and not within one, so a single `ltrim` or `instr` of long text could run for seconds or minutes past it, and over MCP every later call waited.
- Any number of statements in one `--sql` is refused with `sql_denied`, as two are. Several thousand of them ended `duscope mcp`.
