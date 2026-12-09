# Security policy

Last reviewed: 2026-11-15, against the code as built (P5-SEC-01), the MCP server's delete tool
and `clean` among it, with the calls that reach the filesystem listed as
[The filesystem calls](#the-filesystem-calls) describes.

duscope measures directory trees. It reads metadata, writes snapshot indexes of what it found
into its own index directory, and answers queries about them. It opens no network socket.
`duscope mcp` lets agents ask the same questions over stdin and stdout, and `clean` moves what
it is told to the trash. This page says what duscope treats as untrusted, the rule for each
untrusted input, how to report a vulnerability, and how a fix is released.

## Reporting a vulnerability

Report a suspected vulnerability privately, through GitHub's private vulnerability reporting:
[open a report](https://github.com/kawadeomkar/duscope/security/advisories/new) (the
repository's Security tab, then "Report a vulnerability"). Please do not open a public issue,
pull request or discussion about it.

Include what you can:
- the output of `duscope --version`;
- the operating system and filesystem;
- the steps or the input that reproduce the problem;
- the impact as you see it.

The report opens a private advisory that only you and the maintainer can see. A confirmed
vulnerability is fixed in private and released as described under
[Security releases](#security-releases). The disclosure window is 90 days from the report: the
advisory is published with the release that fixes the vulnerability, and no later than 90 days
after the report.

An input that fails a fuzz target in CI may be a vulnerability too, and is handled in private.
The runs' public logs, and the issue the nightly run files, name the target and the kind of
failure. The input and the log are kept only in an artifact encrypted to the maintainer, for 90
days, with one exception: when a change makes a target fail on an input an earlier night saved
in its corpus, that input stays in the corpus cache, in plain text. Every pull request's run can
read it there, an outside contributor's once the maintainer approves the run, until a passing
night saves a newer corpus and GitHub evicts the old entry, a week later. Anyone can encrypt a
bundle to the maintainer, and a pull request's run can upload one of its own making, so the
maintainer opens a pull request's bundle only at a commit of it they have reviewed, and as data
alone ([CONTRIBUTING.md](CONTRIBUTING.md#opening-a-bundle)).

## Supported versions

| Version | Security fixes |
| --- | --- |
| The latest minor release (0.x) | Yes, as its next patch release |
| Earlier minor releases | No |
| 0.0.1, the scaffold that printed its version | No |

Until 1.0, only the latest minor release receives security fixes. If you run an earlier minor,
upgrade.

## Threat model

### What is protected

- **The user's files.** duscope never writes to the trees it scans, apart from the index
  directory when a tree holds it. Outside the index directory it changes only what it is told
  to: `clean` moves or deletes the entries it is given, `-o FILE` writes that file, and
  `agent --skill` writes the skill's files into `.agents/skills/duscope/` and
  `.claude/skills/duscope/` under `--dir` or the working directory. Each writes a regular file
  through a temporary file beside it, made only where nothing is at its name. `agent --skill`
  refuses a symbolic link at each folder below `--dir` and at each skill file before it writes
  anything; it checks by path, so someone who can write those folders while it runs could still
  swap one for a link, and the skill's own files would be written where it leads. Inside it,
  `scans --prune` removes saved scans past keeping, the temporary files of index writes that
  will not finish, and spilled envelopes over a week old, and nothing else: a file in `out`
  without a spill's name stays, and an `out` that is a symbolic link is refused.
- **What the scans reveal.** Every path a scan measured, and its sizes and times, stays private
  to the user who ran the scan, and to the MCP clients that user starts `duscope mcp` for,
  within its `--roots`.
- **The machine.** No input makes duscope run code it does not ship or write outside its index
  directory and the outputs it is asked for, apart from the temporary sort file of a save and
  the index of a scan not kept ([Index files](#3-index-files)). The only programs it starts ask
  the system's file manager to show an entry (`open -R` on macOS; `dbus-send`, then `xdg-open`,
  on Linux), when a person presses `o` in the viewer, with the entry's path as an argument.
  Each untrusted input's memory and time are bounded by a fixed limit or by the size of the tree
  or saved scan it asked about, as [Limits on memory and time](#limits-on-memory-and-time) sets
  out.

### What is not protected

- **Anything the same user, or root, can do.** They can read the scans and the handle key, and
  run duscope with any flag.
- **A filesystem or kernel that misreports metadata.** duscope reports what it is told.
- **The build chain.** Release builds are reproducible and attested, which is how a build can
  be checked ([RELEASING.md](docs/RELEASING.md)), but this model does not cover the toolchain.

### Limits on memory and time

A fixed limit bounds what a client or a file can make duscope hold or do:

| Input | Limit |
| --- | --- |
| An MCP message | 1 MiB; a longer line is refused and skipped. Parsing one holds more than its length while it lasts: about 100 MB for 1 MiB of very small JSON objects (`{"":0}`), the most a single message can cost. With a running call holding such a message, a full queue and another such message being parsed, the server peaked at 232 MB (both measured on arm64 macOS) |
| Requests waiting behind a running call | 64, holding 32 MiB between them once parsed, ids included; past either a request is answered "busy" and never runs |
| A path a client names | 4096 bytes, refused before anything resolves it |
| A running tool call | 10 minutes for `duscope_scan`, 30 seconds for the other tools, counted from before its arguments are checked. The answer comes at the deadline; a verb that reads a saved scan has no point at which to stop and runs to its end, for a time that grows with the scan, and the next call waits for it |
| SQL | 5 s by default, 60 s at most, and SQLite's heap capped at 256 MiB for the whole process. The answer comes by the deadline, or a quarter of a second after it, whatever the statement is doing; the statement itself can run on after its answer for several minutes, about seven on a recent Mac and more on slower hardware, holding the memory it took. Over MCP every later call waits for it to end before its verb runs, since they would share that heap, each within its own deadline: one still waiting at its deadline, even a scan, is answered `deadline_exceeded`, saying it did not run |
| git's files, for `explain` | The caps under [The scanned tree](#4-the-scanned-tree) |
| A file a scan's options name (`--exclude-from`, `--ignore-from`, `[caches] extra`), which `rescan` reads again from a saved scan | 1 MiB each, and only a regular file: a FIFO, a device or a directory is refused unopened |
| An index file | The limits under [Index files](#3-index-files) |
| A compressed import | 1 GiB once decompressed |

Other costs are bounded only by what the user asks duscope to read, and by decision no fixed limit
applies:

- **A scan** takes memory and time that grow with the tree: no limit on its entries or its depth.
  Its memory grows in proportion to the depth, as each directory on the way down holds its name,
  not its path: a chain of 3,000 directories peaked at 11.7 MB, 1.6 MB more than a scan of an
  empty directory (arm64 macOS). Its time grows faster than the depth, and nothing bounds it but
  the tree: duscope reads a tree deeper than `PATH_MAX` whole, so only a cap on depth could bound
  the time of a deep chain, and by decision there is none. A chain of 20,000 directories took
  36 s on macOS; at 3,000 levels a walker that builds no paths took as long as duscope, so that
  time is the kernel's for each open of a deep directory.
- **A query or a verb on a saved scan** takes time and memory that grow with the scan.
- **The files a person names for duscope's settings** (the configuration file, `--classes`
  and `[classes] extra`, `--theme`) are read whole: the user's own, which no MCP tool and no
  saved scan names.

### The four untrusted inputs

#### 1. SQL

This is `query --sql`, and the MCP server's `duscope_query` tool, where an agent writes the
statement.

- SQL runs only through the sandbox (`crates/duscope-core/src/query/sql.rs`).
- **The connection** is separate and read-only, opened on a `mode=ro` URI, with
  `SQLITE_DBCONFIG_DEFENSIVE` set, the schema untrusted, and no attached databases.
- **An authorizer** allows `SELECT`, reads of the index's own tables, and a fixed list of
  functions. It denies everything else: `PRAGMA`, `ATTACH`, writes, `load_extension`, and the
  `sqlite_` tables.
- **One statement** only, which SQLite must call read-only. It is run inside
  `SELECT * FROM (…) LIMIT n+1`, at most 10,000 rows (25 by default).
- **Limits:** SQLite's limits are lowered (statement length, columns, expression depth,
  compound selects, program size, function arguments). A deadline stops the statement (5 s by
  default, `--timeout` up to 60 s), and SQLite's heap is capped at 256 MiB, a cap the whole
  process shares. SQLite looks at the deadline wherever the statement's program loops, within a
  row too, but it cannot stop one function's call, nor a row whose columns are computed without
  a loop. So the statement runs on a thread of its own, which its answer does not wait for past
  the deadline, and the functions whose time grows with the product of their arguments' lengths
  are duscope's own, which stop at the deadline or do not start past it. A statement can still
  run on after its answer for several minutes, about seven on a recent Mac and more on slower
  hardware. Over MCP no later call's verb runs until it has ended, and each call waits for it
  within its own deadline, so a call behind it, even a scan, can be answered
  `deadline_exceeded` without having run.
- **Whole scans:** a statement reads a whole scan, so over MCP `duscope_query` and
  `duscope_schema` read only a scan whose root is a root or lies under one.
- **Fuzzing:** `fuzz/fuzz_targets/sql.rs` fuzzes the sandbox.

#### 2. Agent paths and handles

An agent names paths through the MCP server's tools. A tool writes only to the index directory,
with one exception a person opts into: a server started with `--allow-delete` offers
`duscope_delete`.

- **Handles.** `explain --json` and the `duscope_explain` tool return a handle: an HMAC-SHA256
  tag over the path, its device and inode, its size on disk, the scan, and an expiry fifteen
  minutes on.
  - **The key** is 32 random bytes in `handle.key` in the index directory, mode 0600.
  - **A key that cannot be trusted** issues no handle: a symbolic link in its place, another
    user's key, or one others may read. A warning says why.
  - **Checking a handle:** the tag is compared in constant time before anything in the
    handle is read.
  - **Rejection:** a handle that was changed or has expired is refused, with `handle_invalid`
    or `handle_expired`.
- **Paths.** The server's `--roots` are canonicalised when it starts, and each path an agent
  supplies goes through one check (`crates/duscope-mcp/src/roots.rs`).
  - A path holding a `..` component is refused. A relative path is read from the root of the
    scan the call names, and refused when it names none.
  - The rest is resolved, links included, and refused unless it lies under a root, with
    `refused_path`. A link inside a root that leads out of it is refused like the path it leads
    to, and a root given as a link is the directory it leads to.
  - A part of a path that does not exist (a file deleted since the scan) is kept as written,
    below the deepest part that does.
- **Saved scans.** A client names a saved scan by its id, a prefix of it or `latest`, never by an
  index file, so it cannot reach `--trust`.
  - A saved scan whose root lies outside every root is invisible to it: `scan_not_found`.
  - A saved scan whose root lies above a root is read at that root, as `--under` reads a
    subtree. Its rows stop at the root; the result's `scan` block still names the scan's own
    root and its totals.
- **Deletes.** `clean` acts on the paths a person names and on handles that verify (`--from`).
  - It is a dry run unless `--yes` is given or a person at a terminal types `yes` when it asks.
  - It moves entries to the trash by default. It refuses an entry that is a mount point, and a
    folder that holds one or whose mounts the system cannot tell, since a move would take the
    mounted volume into the trash with it; the mount table is read again just before each move.
  - On Linux the move goes through descriptors, as `--permanent` does: the entry is renamed out
    of a directory reached from `/` without following a link, only when its device and inode
    are still what the plan saw, and never over an entry already in the trash. On macOS,
    where `NSFileManager` moves by path, the same identity is checked by path just before.
  - The exception: where `renameat2` refuses `RENAME_NOREPLACE` (`EINVAL`, `EOPNOTSUPP`), as
    on NFS, 9p and Ceph and on a FUSE filesystem whose server does not offer it (NTFS through
    ntfs-3g among them), or is missing (`ENOSYS`, before Linux 3.15), the name is first looked
    for (`lstat`) and the entry renamed with a plain `renameat` when nothing is there, as
    `mv -n` does. An entry another program makes under that name in between is replaced: in
    the trash on the way in, and at the item's own name when what was moved proves to be
    another entry and is moved back. Only a program writing in that same directory at that
    moment can bring this about.
  - `--permanent` deletes through `openat`, `O_NOFOLLOW` and `unlinkat`, after checking that the
    entry's device and inode are still what the plan saw (a handle's, for an item named by one).

#### 3. Index files

A saved scan is a SQLite file, and an index file may come from anyone: a copy someone sent, a
download, or a file planted where a scan was expected. SQLite files can carry views, triggers,
virtual tables and crafted pages.

- **Location.** An index file is read from the index directory (`--index-dir`,
  `DUSCOPE_INDEX_DIR`, or by default `$XDG_CACHE_HOME/duscope` or the platform's cache
  directory). If `--scan FILE` names a file outside it, duscope refuses before opening the file:
  `untrusted_index`, exit 1. `--trust FILE` lifts that rule for one file and changes nothing
  else.
  - Both paths are resolved first. A link inside the directory to a file outside it counts as
    outside, and `--trust` may name the file by any path to it.
  - The rule holds for the `scans` folder too: an index directory whose `scans` is a symbolic
    link, even one to nothing, is refused with `untrusted_index` before any saved scan is
    listed, read or written there, while the index directory itself may be a link.
- **Every open, trusted or not.** The rules are in `crates/duscope-core/src/index/reader.rs`.
  - **Mode:** read-only and immutable (`mode=ro&immutable=1`), with `SQLITE_DBCONFIG_DEFENSIVE`
    set and the schema untrusted.
  - **Disabled:** views, triggers and attached databases. A view cannot be read, even one that
    takes the name of a table duscope reads, and a trigger never fires.
  - **Limits:** statements of at most 64 KiB, the schema's included, and strings and BLOBs of at
    most 1 MB.
  - **Refused schemas:** a schema with a virtual table, or with more than 256 objects, is
    refused. A schema of millions of objects is stopped while it loads.
  - **Versions:** the major `index_version` must be this build's, and `tool_version` must name
    a duscope version.
  - **Errors:** a refused file is `index_corrupt` or `index_version_mismatch`, exit 5.
  - **Rows:** a row whose ids break the index's layout never makes a verb read for ever, and a
    walk down the tree reads each entry once however the rows lie. A verb that reads such a row
    fails `index_corrupt`, exit 5, and so does one that meets an id no row holds, at the first;
    a verb that does not may answer from the rows it read, with no warning. An `n_entries` past
    the highest id + 1 is refused when the file opens. `scans --check` reads every row: the ids
    run from 0 with none left out, and each entry lies where its parent's ids place it.
- **Indexes are snapshots.** Each index is written to a temporary file and renamed into place.
  Nothing edits an index after that.
- **Permissions.** The index directory and its `scans` and `out` directories are 0700. Each
  index file, each spill file in `out` and the handle key are 0600. duscope gives each its mode as
  it makes it, whatever the umask, and makes each directory on the way to the index directory
  0700 too. duscope still reads a looser directory, a looser index file, or one another user
  owns, but it prints a warning on stderr with the `chmod` that fixes it.
- **A scan not kept.** A verb that scans a tree without saving the scan (`--no-save`, or no index
  directory) writes its index to a directory of its own in the temporary directory,
  `duscope-<verb>-<pid>-<n>`, made 0700 where nothing was. It removes the directory when the verb
  ends, whether it succeeds or fails, and so on Ctrl-C, which duscope handles. A run ended any
  other way (killed by another signal, such as `SIGTERM` or `SIGKILL`, or a crash) leaves the
  directory and the index in it, still 0700, until something else removes them.
- **The sort's temporary files.** While a save builds an index file's indexes, SQLite sorts their
  keys in about 2 MB of memory and writes the rest to a temporary file, in sorted runs. Past 16
  runs, a tree of more than about a million files, it opens a second file to merge them. Both go
  in `SQLITE_TMPDIR` if that is set and writable, else `TMPDIR`, else the first of `/var/tmp`,
  `/usr/tmp` and `/tmp` that is writable, and as a last resort the current directory.
  - **Privacy.** Each file has mode 0600 and is in no directory while it is in use, so no name of
    them remains however the process ends: on Linux SQLite opens it with `O_TMPFILE` where the
    filesystem allows, and otherwise gives it a random name and unlinks it as it opens it. Their
    blocks are freed as a deleted file's are, not wiped. They hold the keys being sorted: a
    directory's name with its parent's id and its own (about a dozen bytes beside the name), and
    a file's size on disk with its id (about a dozen bytes in all). They never hold a file's name
    or a path.
  - **Where they go.** Set `SQLITE_TMPDIR` to choose the directory. Where the temporary
    directory is on another volume than the tree and the index, and that volume is not
    encrypted, the directory names written there stay in its free blocks until they are
    overwritten: set it to a directory on an encrypted volume. The first file is about as large
    as the largest index being built, about 12 MB for a tree of a million files, and the second
    about 1 MB for every 16 runs.
  - **If it fails.** Where the temporary directory is full, or no directory will take the file,
    duscope builds the index file again with the sort in memory, and warns on stderr.

#### 4. The scanned tree

A tree is anyone's: its names, links and sizes are input, as are the files of other tools that
`import` reads.

- **Names are bytes.** The index stores them as BLOBs. JSON carries invalid UTF-8 as a lossy
  `name` and the bytes in base64 (`name_raw`). Output for people (tables, the treemap, and
  messages and logs on stderr) shows control characters as escapes (`\x1b`), so a file name in
  it cannot drive the terminal.
  SVG output escapes names as XML. Names reach an agent as they are, in JSON: a client should
  read them as data, whatever they say.
- **Links.** The scanner never follows symbolic links unless `--follow-symlinks` is given. It
  does not cross onto another filesystem with `-x`, and it does not enter network filesystems
  without `--include-network`. On Linux it does not enter an automount point the kernel has not
  mounted, which reading would mount: under `-x` never, and otherwise only with
  `--include-network`, as a network filesystem.
- **No reads of contents.** The scanner reads file metadata only, never file contents. There are
  two exceptions:
  - the 43-byte `CACHEDIR.TAG` check;
  - `explain`'s FIEMAP ioctl.

  Besides these, it reads the two system tables that describe the layout: macOS's
  `/usr/share/firmlinks` and Linux's `/proc/self/mountinfo`. It writes nothing.

  On macOS an incremental `rescan` also asks libproc which files the scanning user's own
  processes hold open for writing below the root: each such process's descriptors, and each
  vnode descriptor's open flags and path. It needs no privilege, reads no other user's
  processes, and opens none of the files.

  `explain`, and so the `duscope_explain` tool, is not the scanner: for its git facts it reads
  what git reads (`.git` and what it names, `.gitignore`, `info/exclude`, the configuration and
  the file its `core.excludesFile` names, and the repository's index). It parses them and runs
  nothing. It reads each one only when it is a regular file, and never past a cap: 64 KiB for
  `.git` and `commondir`, 1 MiB per configuration file, 1 MiB for all the ignore files of one
  lookup together, 1 GiB for the index. So a FIFO or a device in a repository cannot stall
  `explain` or make it read without end. What a repository's files make it hold is bounded:
  the ignore patterns, parsed, take at most about 45 MB, and the index is held as read, 1 GiB
  at most, or 2 GiB for a split index and the shared index it names. A `.gitignore` that is a
  symbolic link is not followed, as git has not followed one since 2.32.

  A repository's own `core.excludesFile` is honoured even when it names a file outside the
  server's roots, as git honours it. A tree that sets it learns at most whether that file holds a
  pattern matching the item, and whether the pattern marks it precious, or, when the file cannot
  be read, why: its text never comes back.
- **Imports.** `import` reads ncdu's and gdu's JSON and GrandPerspective's XML with in-tree
  streaming parsers.
  - Gzip is decompressed through a 1 GiB cap.
  - Names must be names: no `/` or NUL, not `.` or `..`, at most 64 KiB, and unique in their
    directory.
  - Each format has a fuzz target in `fuzz/`.

### The filesystem calls

`duscope/tests/fs_allowlist.txt` lists, function by function, the calls in the code the binary
is built from that reach the filesystem by a path or a name, and the programs it starts, each with
what reaches it, from whom and why that is safe. A test (`duscope/tests/fs_allowlist.rs`) reads
the code and fails on a call the list does not hold, on an entry whose calls are gone, and on an
entry with no reason written.

- **Covered:** `std::fs`; the `File`, `OpenOptions` and `DirBuilder` constructors; the `Path` and
  `DirEntry` methods that read the filesystem, called or passed as a value; the programs started
  (`Command::new`); SQLite's opens; the libc calls and system calls that take a path, or a name
  in a directory open on a descriptor, from those that open, make, rename or remove an entry to
  the metadata reads of the walk, `clean`'s checks and `scans --check`; and macOS's move to the
  Trash.
- **Not covered:** calls on a descriptor (the walk's listing of a directory, `fstat`), which reach
  only what a listed call opened; `Path::is_file`, `is_dir` and `is_symlink`, which the test
  cannot tell from methods of the same names that read nothing; and what a dependency does inside
  a call, such as SQLite's own temporary files. A call made through one of duscope's own
  functions is listed once, where that function makes it, with who calls it.

### The MCP server

`duscope mcp` speaks JSON-RPC, one message per line, on its stdin and stdout, and has no other
transport. Stdout carries protocol messages alone. The log goes to stderr, with control
characters shown as escapes.

- **Tools.** A tool is its verb's command line, built from arguments checked against its input
  schema and through the roots: an argument the schema does not name is refused, and a value
  is joined to its flag with `=`, so it is never read as a flag.
- **Writes.** `duscope_scan` saves an index, a new file each call unless `max_age` finds a recent
  one; `scans --prune`, which no tool runs, removes old ones. A result past `--max-chars` goes
  to the index directory's `out`, and `duscope_explain` makes `handle.key` where there is none.
  With `--allow-delete`, `duscope_delete` moves entries under the roots to the Trash and never
  deletes one permanently. A root itself is refused, each item needs a handle that verifies and
  the bytes it should free, and a call is a dry run unless it says otherwise. No tool writes
  anywhere else.
- **Limits.** A message is at most 1 MiB; a longer line is refused and skipped. Calls run one
  at a time, in the order they came. At most 64 requests, holding 32 MiB between them once parsed,
  ids included, wait behind the running call: a request past either is answered at once with the
  JSON-RPC error `-31000` and never runs, and the server keeps reading, so a client can still
  cancel. A path is
  at most 4096 bytes. `duscope_scan` has 10 minutes and the other tools 30 seconds before the call
  is answered `deadline_exceeded`, counted from before its arguments are checked;
  `duscope_query`'s statement keeps the sandbox's 5 seconds. A cancelled or expired scan stops
  within one directory per walk worker. The verbs that read saved scans have no point at which
  to stop: one runs to its end, and the next call waits for it.

### No network

The binary opens no network socket. There is no telemetry and no update check, and `cargo deny`
bans the HTTP and TLS crates `reqwest`, `hyper` and `openssl` from the dependency tree.

The one socket it opens is local: while `view` or `scan -i` runs, the terminal library's event
reader (crossterm's) opens a pair of Unix-domain sockets connected only to each other, through
which its signal handler tells the event loop that the window was resized. The pair has no
address, never leaves the process and closes when it exits (DEV-70).

## Security releases

A confirmed vulnerability is fixed like this. The full procedure is in
[RELEASING.md](docs/RELEASING.md#security-releases).

1. The private report becomes a draft GitHub security advisory (GHSA). The fix is made in the
   advisory's temporary private fork, and the reporter is invited to review it.
2. A CVE is requested through GitHub, from the advisory.
3. The fix ships as a patch release of the latest minor, whose changelog has only a `Security`
   section: from `main` when no other change waits there to be released, and otherwise from a
   branch made from the latest release, so that the patch carries the fix alone.
4. The advisory is published with the release.
5. A `RUSTSEC` advisory is filed when a library crate (`duscope-core`, `duscope-walk`,
   `duscope-treemap`, `duscope-tui`, `duscope-mcp`) is affected, so that `cargo audit` reports
   it to the crate's other users.
