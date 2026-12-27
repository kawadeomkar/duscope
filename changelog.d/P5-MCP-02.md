### Added

- A spilled envelope's `preview_truncated`: whether the preview's first row had a value cut short, or was left out, to fit `--max-chars`.
- `duscope mcp` bounds what its tools leave in the index directory, as it starts and after each call: it keeps the newest 16 of its tools' spill files, within 64 MiB together, and the newest 8 scans `duscope_scan` saved, each marked by an empty file named for its id in the index directory's new `mcp/`, and removes the rest. A scan saved and a spill made from a shell are never removed by the server; `scans --prune` removes them as before.

### Changed

- `query --sql` and `duscope_query` hold an answer, its rows, its column names and the statement the envelope repeats, to 16 MiB as JSON writes it, escaped text and base64 counted as written, where they held 256 MiB of the values themselves and counted neither the names nor the statement; past it the statement is refused with `sql_denied`. JSON writes a control character in six bytes, so rows of control characters are refused from about 2.8 MB; the widest answer of 10,000 rows of the bench trees writes 5 MB.
- A JSON envelope is written as it is serialized, to stdout or, once it passes `--max-chars`, to its spill file, instead of being built whole in memory first.
- A spilled envelope's `preview` holds as many of the first five rows as fit in `--max-chars`, a first row that alone does not fit cut short at its longest values.
- Every `duscope mcp` result stays within the `maxResultSizeChars` its tool declares, counted in UTF-16 code units, as a client counts: an envelope spills past `--max-chars` less 1,000, its short envelope fits in that, a failed `duscope_delete` leaves out its plan's last items until it fits and its text says how many, an error's message and hint are cut to fit, and the text block holds at most 600 characters. Over MCP, `duscope_summary`, `duscope_explain`, `duscope_schema` and a `duscope_delete` that succeeds spill too. A server started with `--max-chars 0` declares no size.
- A tool's spill file is named `<scan>-mcp-<verb>-<time>.json`.

### Fixed

- A JSON envelope that says `ok: false`, such as a failed `scans --check`, is written whole past `--max-chars` instead of spilling behind a short envelope that said `ok: true`.
