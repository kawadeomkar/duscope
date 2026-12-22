### Changed

- `query --sql` and `duscope_query` refuse a statement that names a parameter other than `:root_id` and `:root_last`, such as `$root_id`, `@root_id`, `:ROOT_ID`, `?1` or `?`, as a usage error (exit 2) that names it, where the parameter read NULL and the statement answered without a word. Since SQLite reads `#name` and `$name(…)` as parameters too, a statement that holds one is refused the same way.

### Fixed

- `query --sql` holds a statement to its own 100,000 bytes: one within 30 bytes of them is no longer refused for the bytes of the wrapper that limits its rows, and one past them is told that the statement is too long, where both were told that a value passed 1,000,000 bytes.
- A statement that SQLite runs out of room compiling is told that its program, or the memory to compile it, passed what `query --sql` allows, where it was told only that it needed more than 256 MiB of memory: a long `IN` list or expression passes the program's limit with little memory in use, and SQLite reports both alike. A statement that runs out of memory as it runs is still told the memory.
- A `LIKE` or `GLOB` pattern past 1,000 bytes, subqueries nested past the limit and a join of more than 64 tables are refused with `sql_denied` (exit 1), as the other limits are, where they were usage errors (exit 2); a pattern's refusal names its 1,000 bytes. A statement whose misspelt column or table holds words such as "too many" is a usage error, where it was taken for a limit (`sql_denied`).
