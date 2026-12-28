### Added

- `schemas/envelope/ndjson.schema.json` describes every line of `--format ndjson`, and `duscope schema --envelope ndjson` prints it.
- `diff --format ndjson` names both scans in its first line (`old_scan`, `new_scan`) and carries the totals of its `diff` block in its `end` line (`added_bytes`, `removed_bytes`, `net_bytes`, `added_count`, `removed_count`, `changed_count`), as `--json` does.

### Changed

- Every line of `--format ndjson` names its kind in `type`. A verb that answers with one object (`summary`, `explain` of a path, `schema`, `query --sql`, `clean`, `--fields help`, `agent --skill`) writes it as one `result` line, and a failure, the usage errors among them, as one `error` line; each had been a line with no `type`. `export --format ndjson` starts each row with `"type": "entry"`. No row has a field named `type`.
- `query --sql --format ndjson` writes its answer as one line whatever its size; `--max-chars` no longer turns it into a stub.
- `query --plain` writes the column names only under `--header`, as every other verb does; it wrote them on every run.
- A list or an object in a `--plain` field (`via`, `schema`'s `platforms`, and the lists `--fields` or `--detail` add) is written as its JSON, so a path in it holding a comma reads back whole; it was joined with commas.
- `schema --envelope NAME --format ndjson` fails with `usage` (exit 2): a schema is one object, whose own `type` would read as a line's.
- The README states how a `--plain` record splits into its fields and how a field's escapes read back.
