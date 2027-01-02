# Contributing to duscope

This guide covers setup, the tools, the `just` recipes, the package workflow, tests,
benchmarks, packaging and releases. Agents working in this repository read
[CLAUDE.md](CLAUDE.md) first; it states the same rules for a session.

## Prerequisites

- [rustup](https://rustup.rs). The Rust toolchain itself is pinned in `rust-toolchain.toml`
  (1.89), and `just setup` installs it.
- [just](https://just.systems), the task runner.
- [gh](https://cli.github.com), signed in with `gh auth login`, to open pull requests.

Two directories must be on `PATH`:

- rustup's `cargo`, `rustc` and `rustup` proxies. The rustup.rs installer puts them in
  `~/.cargo/bin`. Homebrew's `rustup` is keg-only and keeps them in
  `$(brew --prefix)/opt/rustup/bin` instead; put that directory ahead of any other Rust.
- `~/.cargo/bin` (or `$CARGO_HOME/bin`), where `just setup` installs its tools with
  `cargo install`.

On macOS with Homebrew's rustup, for example:

```sh
export PATH="$(brew --prefix)/opt/rustup/bin:$HOME/.cargo/bin:$PATH"
```

## Setup

```sh
just setup
just check
```

`just setup` installs the pinned toolchain with `rustfmt`, `clippy` and `llvm-tools-preview`,
the stable and nightly toolchains, and the tools in the table below. On macOS it installs GNU
coreutils with Homebrew; on Linux it installs the system packages with `apt-get` (through
`sudo` unless you are root). It skips a tool already installed at its pinned version, so it is
safe to run again after a pin changes.

`just check` is what every pull request must pass: `cargo fmt --check`, clippy with
`-D clippy::all`, the tests, rustdoc with warnings denied, and `cargo deny` (licences, bans,
sources).

## Tool versions

The versions `just setup` installs are pinned at the top of the `justfile`. This table mirrors
them, and the test `p0_repo_02_contributing_tool_versions_match_justfile` fails when the two
disagree, so a pin changes in both places in the same pull request.

| Tool | Version | Installed by | Used for |
| --- | --- | --- | --- |
| `rustup` | 1.89 (`rust-toolchain.toml`), stable, nightly, the dated nightly `fuzz_toolchain` and `pixels_toolchain` (1.90; justfile) | you; the toolchains by `just setup` | 1.89 builds and tests; stable builds the tools below and runs the MSRV job's second leg; the dated nightly runs `just fuzz` as CI does; 1.90 builds the `pixels` feature, whose Sixel encoder needs it, in `just pixels` |
| `just` | any 1.x release | you | the recipes below |
| `gh` | any 2.x release | you | pull requests |
| `cargo-deny` | 0.20.2 | `just setup` | licences, bans, sources and advisories |
| `cargo-fuzz` | 0.13.2 | `just setup` | fuzz targets, on nightly |
| `cargo-llvm-cov` | 0.9.1 | `just setup` | coverage |
| `cargo-deb` | 3.8.0 | `just setup` | the `.deb` packages |
| `cargo-auditable` | 0.7.7 | `just setup` | the dependency list embedded in the binary `just deb` packages, as in the release archives |
| `cargo-dist` | 0.33.1 | `just setup`, from the GitHub tag (later releases are not on crates.io) | release builds (the `dist` command) |
| `hyperfine` | 2.0.0 | `just setup` | the benchmark harness |
| `cargo-mutants` | 27.1.0 | `just setup` | mutation testing of a change (`just mutants`) |
| `mandoc` | system package | `just setup` (apt) on Linux; ships with macOS | linting the man page |
| `lintian` | system package | `just setup` (apt), Linux only | linting the `.deb` packages |
| `xmllint` | system package | `just setup` (apt `libxml2-utils`) on Linux; ships with macOS | validating SVG output |
| `reprepro` | system package | `just setup` (apt), Linux only | the apt repository |
| `gdu` (GNU `du`) | system package | `just setup` (Homebrew `coreutils`), macOS only | the `du` parity tests on macOS |

## Recipes

`just` on its own lists every recipe. A recipe whose package has not landed yet fails with
"not yet implemented".

| Recipe | What it does |
| --- | --- |
| `just setup` | install the pinned toolchains and tools for this platform |
| `just check` | `just fmt`, `just clippy`, `just test`, `just docs` and `just deny`: the pull-request gate |
| `just check-full` | `just check` plus the advisory database and the ignored platform tests; what CI runs (needs the network) |
| `just platform-tests` | the ignored platform tests, by name, in a release build, but for macOS's five FSEvents equality tests, which run from a debug build whose test clock dates their scans; they need root and skip without it (CI runs them under `sudo`, and there a missing prerequisite fails them) |
| `just stress` | the race loops, ignored tests run by name in a release build: each races a change of the tree (an entry swapped for a symbolic link, or exchanged with one) against a clean plan, an MCP tool call, a write, a move to the Trash or a walk, hundreds to thousands of times; `nightly-fuzz.yml`'s stress job runs them |
| `just test-pkg P2-QRY-06` | the tests of one package (names starting `p2_qry_06_`) |
| `just test-crate duscope-core` | the tests of one crate |
| `just mutants [BASE] [ARGS]` | mutation testing of the change since `BASE` (`main`): each line it adds or edits in a tracked Rust file is changed, one mutant at a time, and the tests of its package run on it in a debug build; prints the mutants no test caught and fails on any. Not part of `just check`, and no CI job runs it: it takes minutes to hours |
| `just size [TARGET]` | release build and the stripped binary size against the budget (`size_budget`, 10 MB) |
| `just repro` | the reproducible release build, printing the binary's SHA-256 |
| `just repro-dist TARGET` | a release archive's binary for `TARGET`, built as `release.yml` builds it, printing its SHA-256 (`docs/RELEASING.md` compares it with the archive's) |
| `just fixtures` | build the reference fixture tree under `target/fixtures.noindex` |
| `just golden` | regenerate the golden files after an intended output change |
| `just bench` | the hyperfine harness on the seeded trees |
| `just fuzz TARGET [SECONDS]` | one fuzz target of `fuzz/` for 60 seconds (CI's `fuzz-smoke`; `nightly-fuzz.yml` runs 600), on the dated nightly |
| `just pixels` | the `pixels` feature on `pixels_toolchain` (CI's `pixels` job): clippy over `duscope-treemap`, the binary built with it, and its tests, which run the probe against mocked terminals |
| `just deb [TARGET]` | build the `.deb` package of a musl target (Linux) |

## Package workflow

duscope is built in work packages. Each has an id `P<phase>-<AREA>-<nn>` (`P2-IDX-04`), a
brief and acceptance checks, and one package is one pull request.

1. Branch `<id>-<slug>` from `main`, for example `p2-idx-04-bulk-writer`.
2. Write the package's acceptance checks as tests first, named after the id and the behaviour
   in snake case (`p2_idx_04_rename_is_atomic`), so that `just test-pkg P2-IDX-04` runs them.
3. Run `just test-pkg <ID>` while working and `just check` before opening the pull request.
4. Commit as `<ID>: imperative summary`, with a body that says what changed and why.
5. A user-visible change adds a changelog fragment, `changelog.d/<ID>.md`, with
   keep-a-changelog lines under `### Added`, `### Changed`, `### Fixed` and so on. A pull
   request with nothing user-visible carries the `no-changelog` label instead, set by the
   maintainer. `CHANGELOG.md` is assembled from the fragments at release; never edit it.
6. When `main` moves, rebase onto it; never merge `main` into the branch. Branch protection
   merges only a branch that is up to date with `main` and green in CI, and every pull request
   is squash-merged.

A change that is not yet a package, such as a bug report or a feature idea, starts as an issue
from one of the templates.

## Tests

- `just test-pkg <ID>` runs a package's tests while you work; `just check` is the gate.
- Golden files live in `duscope/tests/golden/`, one copy per OS where the output differs.
  After an intended output change, `just golden` regenerates this platform's copies and lists
  them; [duscope/tests/golden/README.md](duscope/tests/golden/README.md) says how to get the
  other platform's.
- `just check-full` adds the advisory database and the ignored platform tests, which mount
  filesystems and need root on Linux; CI's `platform` job runs them under `sudo`.
- Tests never touch the network, your home directory or your index directory: the
  `duscope-testkit` crate gives every test its own environment.
- Each test's environment is a directory `duscope-test-*` in the system's own temporary
  directory, whatever `TMPDIR` is: your account's on macOS (`getconf DARWIN_USER_TEMP_DIR`),
  `/tmp` on Linux. A test's paths are then as long on every run, and the viewer, which shortens
  a path too long for its line with `…`, shows a test the same text. `TMPDIR` is used only where
  that directory lies in a git repository. Where the two differ, each test process says on
  stderr which it uses. A test removes its directory as it ends; one that was killed leaves it.
- A debug build guards the Trash, with no variable set: on macOS it moves no item of the startup
  volume, whose Trash is your account's own, and on Linux it moves an item only into the Trash
  under `$XDG_DATA_HOME`, and none where that is unset. A test that calls the library in its own
  process, and a `clean --yes` you run from a debug build, then answer `trash_unavailable` and
  leave the item. `DUSCOPE_TEST_TRASH=allow` lifts the guard. A test sets it only where the Trash
  it reaches is its own: on Linux, under the `HOME` the testkit gives a command
  (`duscope/tests/trash_guard.rs`). Where your shell exports `XDG_DATA_HOME` on Linux, the guard
  takes the Trash there for a test's own.
- A build without debug assertions (`cargo test --release`, the platform tests) ignores the
  test variables, `DUSCOPE_TEST_TRASH` among them, so on macOS the tests run duscope there
  through a guard (`crates/duscope-testkit/src/guard.rs`). It refuses, with exit status 86 and a
  line on stderr, each command that could move an item of the startup volume to your own Trash:
  one told to (`--yes`, `--allow-delete`), a `clean` at a terminal, and the interactive viewer
  however it is opened (`view`, `-i`, `--interactive`). It reads the arguments as clap does, by
  the options the binary itself prints (`duscope completions fish` and each verb's `--help`),
  and refuses such a command unless every path it may act on lies elsewhere: the paths it names,
  the working directory for a viewer that names none, and each root of the server. An option
  those leave out (a hidden one) makes such a command refused too, and before the verb, where
  clap may take the next word as its value, any command with a word that may open such a way. A
  test of such a command runs in a debug build, or on a disk image it attaches
  (`DUSCOPE_TEST_PLATFORM=1`).
- Cargo's target directory may lie anywhere (`CARGO_TARGET_DIR`): the fixture tree is built in
  it, and the tests find the binary beside themselves. The nightly coverage job runs the tests
  with it outside the checkout.

## Fuzzing

`just fuzz TARGET [SECONDS]` runs one target of `fuzz/`, on the dated nightly toolchain and
`cargo-fuzz` that `just setup` installs. CI's `fuzz-smoke` runs each target for 60 seconds on
`main` and on pull requests into it or labelled `full-ci`, and `nightly-fuzz.yml` for ten minutes
a night. An input that fails a target may be a vulnerability, so their logs, and the issue the
nightly run files, say only which target failed and how
([SECURITY.md](SECURITY.md#reporting-a-vulnerability)). The input and libFuzzer's output go in
the run's artifact `fuzz-TARGET`, encrypted with [age](https://age-encryption.org) to the
repository variable `FUZZ_AGE_RECIPIENT`, for the maintainer alone. GitHub deletes the artifact
after 90 days.

When `fuzz-smoke` fails on your pull request, its log says which target failed and how. A target
that does not build fails the step before the fuzzing, with the compiler's errors in the log.
Run the target on your machine, for longer than CI does if need be:

```sh
just fuzz TARGET 600
```

libFuzzer stops at the first input that fails, keeps it in `fuzz/artifacts/TARGET/`, and prints
its message and stack. To run the target on that input again:

```sh
cd fuzz && cargo +"$(just --evaluate fuzz_toolchain)" fuzz run TARGET artifacts/TARGET/FILE -- -timeout=30
```

CI starts from the corpus the nightly runs have grown, which your machine does not have, so it
can find an input your run does not. If the target passes for you, say so in the pull request.
The maintainer can open the run's bundle, if it kept one: a run from a fork keeps nothing when
GitHub withholds the repository's variables from it, and its log then says so.

### Opening a bundle

`age` does not say who made a bundle, and a pull request's run can upload one of its own making:
a pull request's bundle is that pull request's own output, no more trusted than its code. The
commands below read a bundle as data alone. They decrypt it into a new directory outside the
checkout, refuse it if it holds anything but `artifacts/TARGET.log` and plain files in
`artifacts/TARGET/` (a link, for one, in whatever form), write those files there themselves, and
give the target the inputs by path. First they check out the commit the run was made for (a pull
request's head, which the run tested merged into the branch it targets), since an input fails
the code it was found on. For a pull request, that is the pull request's code, which `cargo`
then builds and runs on your machine: open a pull request's bundle only once you have reviewed
that commit, or open only the bundles of `main`'s runs.

From the root of a clean checkout, with `RUN` the run's id and `KEY` the file with the private
key:

```sh
sha=$(gh run view RUN --json headSha -q .headSha) &&
  git fetch origin "$sha" && git checkout --detach "$sha" &&
  dir=$(mktemp -d "${TMPDIR:-/tmp}/fuzz-TARGET.XXXXXX") &&
  gh run download RUN -n fuzz-TARGET -D "$dir/dl" &&
  age -d -i KEY -o "$dir/bundle.tar.gz" "$dir/dl/fuzz-TARGET.tar.gz.age" &&
  (cd "$dir" && /usr/bin/python3 -I -c '
import gzip, io, os, re, signal, sys, tarfile
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.pthread_sigmask(signal.SIG_UNBLOCK, [signal.SIGALRM])
signal.alarm(30)
d, t = sys.argv[1:3]
os.mkdir(d + "/artifacts", 0o700)
os.mkdir(d + "/artifacts/" + t, 0o700)
raw = gzip.open(d + "/bundle.tar.gz").read((64 << 20) + 1)
if len(raw) > 64 << 20:
    sys.exit("refused: more than 64 MiB")
with tarfile.open(fileobj=io.BytesIO(raw), mode="r:") as z:
    end = 0
    for m in z:
        end = m.offset_data + -(-m.size // 512) * 512
        if z.offset != end:
            sys.exit("refused: %a is not where its size says" % m.name)
        n = m.name.rstrip("/") if m.isdir() else m.name
        if m.isdir() and n in ("artifacts", "artifacts/" + t):
            continue
        p = n.split("/")
        regular = m.type in (tarfile.REGTYPE, tarfile.AREGTYPE) and m.sparse is None and m.size >= 0
        named = p[:-1] == ["artifacts", t] and re.fullmatch("[A-Za-z0-9][A-Za-z0-9._-]*", p[-1])
        if not (regular and (named or n == "artifacts/" + t + ".log")):
            sys.exit("refused: %a" % m.name)
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        with os.fdopen(os.open(d + "/" + n, flags, 0o600), "wb") as f:
            f.write(z.extractfile(m).read())
if raw[end:].strip(b"\0"):
    sys.exit("refused: unread data at byte %d" % end)
if not os.path.isfile(d + "/artifacts/" + t + ".log"):
    sys.exit("refused: no log")
' "$dir" TARGET) &&
  (cd fuzz && cargo +"$(just --evaluate fuzz_toolchain)" fuzz run TARGET "$dir/artifacts/TARGET" \
    -- -runs=0 -timeout=30 -artifact_prefix="$dir/")
```

No `tar` runs: the Python program reads the bundle, as a gzipped tar archive and as nothing else, so
a zip, an mtree file or any other format `tar` would also read is refused. It makes `artifacts` and
`artifacts/TARGET` in `$dir` (mode 0700), and writes in them only regular files that it creates,
`artifacts/TARGET.log` and the inputs in `artifacts/TARGET/`, whose names hold letters, digits, `.`,
`_` and `-` alone and start with a letter or a digit, as libFuzzer's do. On anything else in the
bundle (a link, a device, a sparse file, a directory of its own, another name, a name twice, a
header it cannot read, a member whose size does not match where the next header starts, anything
after the archive's end), on a bundle over 64 MiB and on one without the log, it refuses the whole
bundle, and the commands stop before the target runs; the files it wrote before then stay in `$dir`,
so delete it. It ends itself after 30 seconds, even if the shell ignores or blocks the signal, far
longer than an honest bundle takes, in case a header keeps the `tarfile` of a Python without the fix
for CVE-2024-6232 busy. It makes no link and writes nothing outside `$dir`. The download goes to
`$dir/dl`, apart from what the program reads and writes, and the program runs from `$dir` with `-I`,
so it loads no Python module from the checkout or from your environment. It needs
`/usr/bin/python3`, which comes with the Command Line Tools that `cargo` needs on macOS anyway, and
with most Linux distributions. The target runs once on each input in `$dir/artifacts/TARGET/`
(`-runs=0`) and fails as the run did; libFuzzer writes its copy of the input that fails to `$dir`
(`-artifact_prefix`), not to the checkout. The output of the run's fuzzing is in
`$dir/artifacts/TARGET.log`. Read it with `cat -v "$dir/artifacts/TARGET.log" | LESSOPEN= less`:
`cat -v` writes each control character but tab and newline as text, `^[` for an escape, so none
reaches the terminal whatever `$LESS` says, and the empty `LESSOPEN` keeps `less` from running a
preprocessor on it. A run that kept the log alone, of the kind `no input`, failed before libFuzzer
found an input, and the log says why. `git switch -` returns to your branch.

## Benchmarks

`just bench` runs the hyperfine harness on the seeded trees: [bench/README.md](bench/README.md)
has the trees, the pinned competitors, the result file and the thread sweep. CI's
`bench-regression` job measures duscope on T1 in every pull request; the nightly job on the
bench runners measures the full matrix.

## Packages and releases

`just deb` builds a `.deb` on Linux with `musl-tools`, the musl target and `cargo-auditable`
installed (`just setup` installs them); it writes the man page and completions afresh each time.
Releases are cut by the maintainer from a signed tag, following
[docs/RELEASING.md](docs/RELEASING.md) step by step; `release.yml` builds, attests and publishes
everything, and nothing is published by hand.

## Pull requests

Open the pull request with `gh pr create --base main`, titled `<ID>: <package title>`. The
template asks for what was done; each acceptance check with its result on macOS and on Linux
(the local run, and the CI run for the other platform); anything the specification did not
cover and how it was decided; whether the change deviates from the specification; the
changelog fragment; and, as the last line, the `Tracker:` line.

If the specification is wrong, incomplete or impossible, push the tests you have, open a draft
pull request titled `<ID>: BLOCKED — proposed deviation` whose body holds the proposed entry
(finding, evidence, proposal rows revised, packages affected, proposed change), and stop.

## Licence

duscope is licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
option. Unless you explicitly state otherwise, any contribution intentionally submitted for
inclusion in duscope by you, as defined in the Apache-2.0 license, shall be dual licensed as
above, without any additional terms or conditions.
