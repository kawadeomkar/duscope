### Security

- `query --sql` and `duscope_query` now interrupt a statement at its `--timeout`. Over a saved scan whose pages lead back to one another, a statement that SQLite works through in one step ran on for ever after its `sql_timeout` answer, holding a core and the memory it took, and `duscope mcp` answered every later call `deadline_exceeded` until it was restarted. Such a statement now ends by its answer, within a tenth of a second of the deadline; only a function's call under way still runs to its end first, which can take several minutes.
