### Changed

- `agent`, `man` and `completions`, which print text of their own, refuse `--json`, `--plain`, `--format`, `-o`, `--max-chars`, `--fields`, `--detail`, `--header` and `-0` with a usage error (exit 2), where they ignored them; under `--json` the error is an envelope. `mcp` refuses the same flags but `--max-chars`, which caps its results, with the error on stderr, since its stdout is the protocol. Each verb's help and the manual page say so.
- `agent --skill --json` (and `--format json`) answers with an envelope: `written`, the paths of the files the skill was written to, beside the shared fields `ok`, `schema_version`, `tool`, `warnings` and `next`, where it printed a path a line as without `--json`. `schemas/README.md` describes it, and the object `--fields help --json` prints; neither has a schema file.
- `--fields` and `--detail` are refused with a usage error by the verbs that list no rows (`explain PATH`, `summary`, `schema`, `clean`, `query`, `export`, `render`, `view`), where those ignored them, `--fields help` included.
- `--cursor` is a flag of `top`, `stale` and `caches`, the verbs that page, alone: the help of the others no longer lists it, and given to one of them it still fails with `invalid_cursor`, which now names the verbs that page.
- `--fields help --json` adds `tool`, `warnings` and `next` to its object, as every envelope has them.
- `duscope WORD`, with no verb, where nothing is named WORD and WORD is within two letters of a verb's name, fails with a usage error that names the verb (`tpo is neither a verb nor a path`, `Run duscope top`), where it failed with `scan_not_found`; `./WORD` is still looked for as a path.
- The help of `--limit` states the default of 25 rows and the cap of 100 that `-o FILE` lifts; `diff`'s says that it does not page. The help of `--max-chars` says the file it writes stays until `scans --prune`, which removes those over a week old. `clean`'s line in the verb list and the help of `--yes` say that a `yes` typed at a terminal acts too.
- The manual page lists each flag under the verbs that take it: the scan flags once, naming the verbs that take them, and each verb's own flags under that verb, where `duscope scan`'s own flags (the treemap's, `--save`, `--reuse`) appeared among the output options every verb takes. The output options say which verbs refuse them, and the page ends with the address of this release's documents.
- The next page's hint is the command as it was parsed, with the path in its place: it never keeps `-o` however it was spelled (`-qo FILE`, `-oFILE`, `--output=FILE`), and a flag's value that equals the path stays that value.
- A command duscope suggests (a hint, the treemap's `next` line, `clean`'s commands) quotes a single quote in a path as `'"'"'`, where it wrote `'\''`, so that it holds a backslash only where the path does and pastes as shown wherever a display escapes backslashes.
- `export` writes none of its formats to a terminal, where it refused only `--format gpscan` on a terminal's stdout: with stdout a terminal, or an `-o` file that opens one (`-o /dev/tty`), every format fails with a usage error (exit 2) whose hint names `-o FILE` and a pipe, before any scan, and writes none of the export (under `--format ndjson` the failure is the error envelope, as every failure in that format is). A file or a pipe still gets the data byte for byte, nothing in it escaped. `export`'s help says so.
- The message of `--no-scan` without a saved scan with this command's scan options says so, and its hint names `duscope scans` to list the path's saved scans.

### Deprecated

- `explain --clones` is now `explain --extents`; `--clones` works until the next minor release, with a `deprecated_flag` warning.
- `mcp --log-level` gives way to the global `-q`, `-v` and `--debug`, which now set the server's log; `--log-level` works until the next minor release, with a warning on stderr.

### Security

- A verb that scans with no saved scan to keep (`--no-save`, or no index directory) puts its index in a directory named `duscope-<verb>-` and 16 hex digits from the system's random source, where the name was the process id and a count, which another user of a shared temporary directory could make first and so make the verb fail.
- A usage error clap writes (an unknown flag, a value it refuses) shows the argument it repeats with a backslash as `\\`, and a control, bidirectional formatting, zero-width or line-separator character as `\x` and its code point, where it escaped control characters alone, so that `--bo\x1bgus` typed and `--bo` ESC `gus` no longer look the same.
- A saved scan's options are compared, and its `one_file_system` read, as the file spells them, so an index whose options hold `serde_json`'s private raw-value key no longer reads as another scan's options.
