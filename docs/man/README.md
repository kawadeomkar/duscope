# The manual page

`duscope man` prints the page in roff, and `duscope man | mandoc -a` (or `man -l -`) shows it. Packages install it as `duscope.1`.

The page is generated from the clap tree, so a flag added to the command line is in the page and the shell completions without further work. `clap_mangen` writes the name, the synopsis, the description and the options. Each flag is described once: the scan and output flags of `duscope` itself under SCAN OPTIONS and OUTPUT OPTIONS, the filters the list verbs share under FILTER OPTIONS, and under VERBS each verb with its usage and the flags only it takes. Flags marked hidden (the test-only ones) are left out of the page and the completions.

The sections clap knows nothing of are written by hand in roff, in `duscope/src/verbs/man/`:

| File | Section |
| --- | --- |
| `viewer.roff` | INTERACTIVE VIEWER: how `view` and `scan -i` find their scan and when they refuse to start, the screen and its panes, the four views, every key, and the mark pane that moves marked entries to the Trash |
| `clean.roff` | CLEANING UP: what `clean`'s plan holds and when it acts, each reason it refuses an item, the Trash on each platform against `--permanent`, and `--from` handles |
| `sql.roff` | SQL QUERIES: the saved scan `query --sql` reads, what a statement may do and what is refused (`sql_denied`), duscope's functions and parameters, the row, time (`sql_timeout`) and memory limits, and the output |
| `mcp.roff` | MCP SERVER: what `duscope mcp` serves and how, the `--roots` rule, each tool, the limits, and the commands that register it with Claude Code, Codex CLI and Gemini CLI |
| `agent.roff` | AGENTS: the format a verb writes for an agent's client, the briefing `duscope agent` prints, and the skill `--skill` writes |
| `environment.roff` | ENVIRONMENT: every variable duscope reads (the `DUSCOPE_TEST_*` knobs are never documented) |
| `exit-status.roff` | EXIT STATUS: the exit codes of the conventions |
| `files.roff` | FILES: the configuration file, saved scans, the handle key, spilled envelopes (`out/`), theme files, classes and caches tables, ignore and pattern files |
| `examples.roff` | EXAMPLES |
| `caveats.roff` | CAVEATS: where duscope differs from what a `du` user expects (`-x` inside a macOS volume group and on Linux, hard links charged outside a path, `--follow-symlinks`, Full Disk Access on macOS, Linux automount points not yet mounted and links that lead to them, `--exclude-caches` markers, case-sensitive patterns, a pattern ending in `/` and the scans an earlier duscope saved with one), what an incremental `rescan` on macOS cannot see, and the pointers to `docs/limits.md` and `docs/troubleshooting.md` |

They live beside the code rather than in this directory because the published crate ships only its `src/`, and the page is built into the binary. `duscope/src/verbs/man.rs` checks that every visible flag appears in the page and no hidden one does, that the viewer's key list names the keys of its key map (`duscope_tui::key_rows`, what `?` lists) row by row, that CLEANING UP lists every reason `clean` refuses an item for, that MCP SERVER lists the tools the server ships (`duscope_mcp::tools::shipped`), that SQL QUERIES names the tables, duscope's functions and the limits of the sandbox (`duscope_core::query::sql`), and that AGENTS names the folders the skill is written to. `mandoc -T lint` checks the roff. The README's key table is held to the same key map by `duscope/tests/readme.rs`.

`duscope completions bash|zsh|fish|elvish|powershell` prints the completion script for a shell. The tests check that bash, zsh and fish load it.
