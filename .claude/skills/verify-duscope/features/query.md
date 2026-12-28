# query

`query` runs one read-only SQL statement over a saved scan's tables, in a sandbox: 25 rows
without a LIMIT, 10,000 at most, 5 seconds. `schema` lists the tables and columns it reads.

## Sub-features

- `query-select` answers a SELECT with `result.columns` and `result.rows`.
- `query-names` gives names, which are bytes, as `{"$bytes": base64}` unless cast to text.
- `query-refuse` refuses a statement that writes, or more than one statement (`sql_denied`).
- `query-limits` caps the rows (`--max-rows`) and the time (`--timeout`, `sql_timeout`).

## How to get to it (user POV)

- `duscope query --sql "SELECT …" PATH --json`.
- `duscope schema --json` for the tables (see [utilities](./utilities.md)).
- Over MCP, `duscope_query` and `duscope_schema` (see [mcp](./mcp.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh`.

- **Select.** Run `"$V"/cli.sh "$ROOT" query -- "$BIN" query --sql "SELECT CAST(name AS TEXT) AS name, allocated FROM files ORDER BY allocated DESC, name LIMIT 3" "$TREE" --json`.
  Exit 0; `result.columns` `["name", "allocated"]`; `result.rows`
  `[["big.again", 262144], ["big.bin", 262144], ["clip.mp4", 131072]]`; `row_count` 3.
- **Bytes.** The same without the cast: each name is `{"$bytes": "<base64>"}`; `YmlnLmJpbg==`
  is `big.bin`.
- **Refused write.** Run `"$V"/cli.sh "$ROOT" query-write -- "$BIN" query --sql "DELETE FROM files" "$TREE" --json`.
  A non-zero exit; `error.code` `sql_denied`, `error.message` says the statement writes. A
  second `query` of `count(*)` still gives 8 files.
- **Tables.** Run `"$V"/cli.sh "$ROOT" schema -- "$BIN" schema --json`. `result.tables[].name`
  includes `files`, `dirs`, `hardlinks`, `scan_meta`, `type_stats`.

## Gotchas

- The table is `files`, not `entries`: `SELECT … FROM entries` answers `usage`, `no such table`.
- Order ties need a second key (`, name`) for a stable answer: the two links of `big.bin` weigh
  the same.
- The first `query` of a path with no saved scan scans and saves it, as `top` does.
- Same on both platforms for these rows; `allocated` of a `dirs` row differs with ext4's block.
