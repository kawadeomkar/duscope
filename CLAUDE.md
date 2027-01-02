# duscope — agent instructions

duscope is a Rust disk-usage analyzer: a parallel scanner, a SQLite index with precomputed
subtree totals, twelve query verbs with one JSON envelope, a terminal treemap, and an MCP server.
The design is fixed by two documents; read the parts a task cites before writing code:
- plan/SPEC.md — the work packages, acceptance checks, conventions (plan/ is gitignored: it
  lives on the author's machine, never in the repository)
- plan/PROPOSAL.md — the why; its "Implementation specification" section wins any conflict

## Invariants (never trade these away in a package)
- Platform-neutral core: nothing above duscope-walk knows the OS; a platform-only fact is a
  nullable field marked `platforms`, never a verb or flag that exists on one OS.
- Linux and macOS are both first-class: every change builds, tests and benchmarks on both.
- The scanner never follows symlinks by default, never reads file contents (the 43-byte
  CACHEDIR.TAG check and explain's FIEMAP ioctl are the only exceptions, beside the two system
  tables that describe the layout, macOS's /usr/share/firmlinks and Linux's
  /proc/self/mountinfo, each read whole, and explain's reads of git's files, each a regular
  file under a cap, through duscope_walk::read_regular), never writes.
- Indexes are immutable snapshots: a rescan writes a new file; nothing edits an index in place.
- Names are bytes (BLOB in the index); the envelope adds name_raw, path_raw and
  project_root_raw only for invalid UTF-8.
- The envelope changes additively only; every list verb's rows are `entries` plus the shared
  fields; summary, schema, explain, query and clean return one object.
- In --json, --plain and mcp modes nothing but the payload reaches stdout; humans get stderr.
- clean moves nothing until --yes or a person types `yes` at its prompt; trash by default;
  --permanent re-checks (dev, ino) first.
- The binary opens no network socket. No telemetry, no update checks, no HTTP crates.
- One binary, one package: no component feature flags. The only Cargo feature is `pixels`.
- A new dependency needs a row in DEPENDENCIES.md, a cargo deny pass, and the size budget
  (<= 11 MB stripped) and build budget (<= 120 s) to hold. Never add: rmcp or tokio to the
  binary, resvg, jaq-core, objc2-core-services, catppuccin, supports-color, terminal_size.

## Commands
- `just setup`      install the pinned tools for this platform (see CONTRIBUTING.md)
- `just check`      fmt + clippy -D clippy::all + tests + doc + deny (licenses, bans, sources)
- `just check-full` check + advisory database + ignored platform tests (what CI runs)
- `just test-pkg P2-QRY-06`   the tests of one package (name prefix p2_qry_06)
- `just test-crate duscope-core`
- `just fixtures`   build the reference tree under target/fixtures.noindex (`--force` rebuilds)
- `just golden`     regenerate golden files after an intended output change (review the diff)
- `just bench`      hyperfine harness on the three seeded trees (results in bench/results)
- `just size`       release build, strip, print the binary size against the budget
- `just repro`      the reproducible host build, made twice and compared by CI's `repro` job
- `just repro-dist <target>`   the build release.yml makes for one target (dist profile)
- `just deb`        build the .deb packages locally
- `just fuzz <target> [seconds]`   one fuzz target on the pinned nightly (`fuzz_toolchain`; 60 s)

## Code conventions
- Rust 1.89 (rust-toolchain.toml). Edition 2024. `cargo fmt` defaults; clippy config in
  Cargo.toml [workspace.lints]; clippy::all and pedantic are errors, except three pedantic lints set
  to allow (module_name_repetitions, must_use_candidate, missing_errors_doc) and those the table
  sets to warn until their warnings are fixed.
- `#![forbid(unsafe_code)]` in every crate except duscope-walk, whose `src/platform/` modules
  (macos/, linux/, posix/) hold the only `unsafe` blocks, each with a `// SAFETY:` comment.
- Errors: one `thiserror` enum per public interface, not per crate (duscope-walk has five); the
  binary turns each into its `Failure`; every error that reaches a user maps to an exit code and
  an error `code` from the conventions appendix.
- No `unwrap`/`expect` outside tests (`#![cfg_attr(test, allow(clippy::unwrap_used,
  clippy::expect_used))]` at each crate root); no `print!` or `println!` anywhere
  (`clippy::print_stdout`, which no module allows); stdout is written in three places alone, which
  the lint does not check: duscope/src/out/ (the --json and --plain payloads and the human output),
  the transport `duscope mcp` starts, and the viewer's terminal; logging via the `log` facade.
- Flag, field, warning and error names follow plan/SPEC.md "Conventions appendix"; a new name
  is a conventions change, not a local choice.
- Platform code is `cfg(target_os = ...)` inside duscope-walk/src/platform/; a `cfg` anywhere
  else is a review question.

## Tests
- Write the acceptance checks of the package as tests first; name them `<id>_<behaviour>`.
- Golden tests compare `--json`, `--plain` and treemap buffers against duscope/tests/golden/,
  one snapshot per OS where output differs (`@macos` / `@linux` suffix), regenerated on both
  platforms in the same PR; property tests beside the code (proptest); PTY tests in
  duscope/tests/pty/; fuzz targets in fuzz/. The duscope-testkit crate sets up the environment
  of every command a test runs (temp HOME, XDG dirs, DUSCOPE_INDEX_DIR, TZ=UTC, LC_ALL=C.UTF-8,
  NO_COLOR unset, 80x24, DUSCOPE_TEST_NOW). It cannot change the test process's own
  environment, so a test calling library code passes those values from the `TestEnv`
  accessors. Never set them by hand.
- Run `just test-pkg <ID>` while working and `just check` before opening the PR; it must be green.
- Never modify, skip or ignore a test outside your package; report it in the PR instead.

Each rule with what holds it; where it says review, no check holds that part yet.

| Rule | Held by |
|---|---|
| Test-only knobs are `DUSCOPE_TEST_*` env vars; the binary reads one in a debug build alone, behind `cfg!(debug_assertions)` or `#[cfg(debug_assertions)]` | `just size` (CI's size jobs) for a knob's name in the release binary; duscope/tests/release_build.rs for its effect |
| Tests never touch the network, the real home directory, the user's index directory or the account's Trash. | testkit's `TestEnv` for the home and index directories, in every test file that runs the binary (crates/duscope-testkit/tests/testenv_everywhere.rs, which exempts one); for the Trash, in the test process too, a debug build's guard, on unless `DUSCOPE_TEST_TRASH=allow` (the test in crates/duscope-walk/src/platform/mod.rs, and the two trash_guard.rs test files on Linux), and in a release build on macOS testkit's (crates/duscope-testkit/src/guard.rs); review for the network, for other library calls in the test process, for a test that sets `allow`, and on Linux for a shell that exports `XDG_DATA_HOME`, whose Trash the guard takes for a test's own |
| To see a change working in the real app (a verb's envelope, the viewer, an MCP tool), drive it with the verify-duscope skill (`.claude/skills/verify-duscope/`): a debug build in a fresh run root with testkit's environment; never the binary bare. | the skill's `gate.py` for the commands its drivers run; review otherwise |
| A PTY test looks for text in `Screen::logical_text()`, which joins wrapped rows; `row_text` is for a row asked for by its number | clippy.toml's `disallowed-methods`, in `just clippy` and `just pixels` |
| A test environment's path has the same length whatever `TMPDIR` is: testkit makes each in the system's temporary directory (CONTRIBUTING.md says when not) | crates/duscope-testkit/tests/environment_path.rs; the tests in crates/duscope-testkit/src/base.rs |
| A skill names the function, type or constant it means and says the statement in words, never a line number | duscope/tests/skills.rs, in `just test`, for SKILL.md and .tla files |
| A change's tests fail on the plausible broken versions of it | `just mutants` over the change (not in `just check`); review |
| No test expects a scan id or an order of ids: under DUSCOPE_TEST_NOW an id is the same on every run in one checkout, but it comes from the root's path, so it differs between checkouts. There `latest` is the last scan saved, whatever the ids, except that an import and a `--test-now` scan keep the time they are given | duscope/tests/test_clock.rs for the ids and `latest`; review for what a test expects |
| An error arm names each errno it maps | review |
| A text (commit, PR body, comment, doc) claims no more than the code does; a bound is given as measured | review |
| Stated under Code conventions: `unwrap`/`expect`, `print!`/`println!` | the workspace lints, in `just clippy` |
| Stated under Code conventions: `unsafe` | `#![forbid(unsafe_code)]` in the other crates; review for each `// SAFETY:` comment |
| Stated under Code conventions: a `cfg` outside duscope-walk/src/platform/ | review |
| Stated under Invariants: a new dependency | `just deny`; duscope/tests/dependencies.rs for its DEPENDENCIES.md row; CI's size and build-time jobs |
| Stated under Pull requests: no link to a Claude Code session, no session trailer | review |

## Working beside other agents
- You have one package; the author claimed it in the Tracker (Owner, In progress) before this
  session. Other packages are in flight at the same time.
- Touch only the crates in your row; a file in them that your row does not list is fine unless
  another in-flight package lists it. If you need such a file, or another crate, stop and ask
  in your PR; never edit it.
- Branch `<id>-<slug>` from main; rebase onto main, never merge, when main moves. There is no
  merge queue: branch protection requires the branch to be up to date with main, and CI must
  pass on the up-to-date branch before it merges.
- Every user-visible change gets a fragment `changelog.d/<ID>.md` (keep-a-changelog lines under
  `### Added` / `### Changed` / `### Fixed` …). No fragment means the `no-changelog` label, set
  by the author. Never edit CHANGELOG.md directly: the `REL: vX.Y.Z` pull request assembles
  it with scripts/changelog.py before the release is tagged.

## Pull requests
- One package per PR. Title `P2-IDX-04: <package title>`. Body from the template: what was
  done, each acceptance check with its result here and the CI link for the other platform,
  anything the spec did not cover and how it was decided, the changelog fragment, and last a
  `Tracker: <ID> In review — <one-line status>` line (`Blocked` on a deviation draft).
- Commits: `<ID>: imperative summary`, then a body that says what and why. A
  `Co-Authored-By: Claude <model> <noreply@anthropic.com>` trailer is fine; never put a
  `Claude-Session:` trailer or a link to a Claude Code session in any file, commit or PR.
- Do not widen a package. If the spec is wrong, incomplete or impossible, push your tests, open
  a draft PR titled `<ID>: BLOCKED — proposed deviation` with the proposed entry (finding,
  evidence, proposal row revised, packages affected, change), and stop.
- A package has a Size (S: one session, M: a few, L: the ceiling). If yours is clearly larger
  than its size, stop and propose a split in the PR.

## Repository map
crates/duscope-walk (scanner, platform providers, FFI) · crates/duscope-core (arena, accounting,
index, queries, envelope types) · crates/duscope-treemap (layout, static render, SVG/PNG) ·
crates/duscope-tui (interactive viewer) · crates/duscope-mcp (stdio JSON-RPC layer) ·
crates/duscope-testkit (test environment, dev only) · duscope (the binary: clap, output layer,
verbs) · schemas/ · tests/ · bench/ · fuzz/ · docs/ (public documentation) · plan/ (gitignored
spec) · debian/ · changelog.d/ · .github/workflows/
