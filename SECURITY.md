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
read it there, an outside contributor's once the maintainer approves the run. The corpus only
grows: each night starts from the newest one saved, nothing removes an input from it, and a
passing night saves the whole directory under a new key, so the input stays in every later
corpus. The exposure ends when the release that fixes the failure is out, not when GitHub
evicts an entry. Anyone can encrypt a
bundle to the maintainer, and a pull request's run can upload one of its own making, so the
maintainer opens a pull request's bundle only at a commit of it they have reviewed, and as data
alone ([CONTRIBUTING.md](CONTRIBUTING.md#opening-a-bundle)).

A race loop that fails in the nightly stress job (`stress (ubuntu-24.04)` and
`stress (macos-26)` in nightly-fuzz.yml, which run `just stress`) may be a vulnerability as
well, and is handled the same way. Its log is the tests' output, which says no more than the
loops in the repository do; no issue is filed for it, and a red stress job holds the tag of the
next release, unless that is a patch ([docs/RELEASING.md](docs/RELEASING.md), step 1 and
[Patch releases](docs/RELEASING.md#patch-releases)).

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
  `.claude/skills/duscope/` under `--dir` or the working directory. `agent --skill` writes each
  file through a temporary file beside it, made only where nothing is at its name, and refuses
  a symbolic link at each folder below `--dir` and at each skill file before it writes
  anything; it checks by path, so someone who can write those folders while it runs could
  still swap one for a link, and the skill's own files would be written where it leads. Inside
  the index directory, `scans --prune` removes saved scans past keeping, the temporary files
  of index writes that will not finish, and spilled envelopes over a week old, and nothing
  else: a file in `out` without a spill's name stays, and an `out` that is a symbolic link is
  refused. An MCP server removes, as it starts and after each call, its tools' spilled
  envelopes past the newest 16 or 64 MiB, and the scans its tools saved past the newest 8, each
  with the empty file in the index directory's `mcp` that marks it; a scan or a spill made from
  a shell has no such mark or name, and the server never removes it. A directory on the way to
  an entry given to `clean`, swapped for a symbolic link while it runs, leads it to no other
  entry, for the Trash as for `--permanent`; the moments
  that are left on macOS are in
  [limits.md](docs/limits.md#the-trash-takes-an-item-by-its-folders-id-macos).

  `-o FILE` follows these rules for every verb and every user, root included, whatever Linux's
  `fs.protected_*` settings ([troubleshooting](docs/troubleshooting.md#writing--o-file) compares
  them). duscope opens FILE without making or emptying it. It judges what each open reached, FILE
  itself and FILE's folder as named, never the folder a link leads to or who made a link. A folder
  is **shared** when its mode has the sticky bit and lets its group or every user write, as `/tmp`
  does; one that only an ACL lets others write is not seen as shared.
  - **Replaced:** a regular file, a symbolic or a hard link to one, or nothing. The output goes to
    a new `.FILE.<…>.part` beside FILE (the process id and 16 random hex digits, made only where
    nothing is, eight names tried) and is renamed over FILE once whole. What a link led to is left
    as it was, and so is FILE when the command fails. The new FILE has the mode of any new file
    or, when the open reached the user's own file, its bits less the umask, and the bits the umask
    takes away only when FILE itself is that file, under its only name, in a folder that is not
    shared.
  - **Written through:** a FIFO, a terminal or another character device, with no flag of the open
    changed; a write that would wait for room waits. No open of FILE but a descriptor's name
    waits: a FIFO nobody reads yet is tried again after a short pause, while these rules allow it,
    until a reader comes or the run is stopped. `/dev/stdin`, `/dev/stdout`, `/dev/stderr`,
    `/dev/fd/N` and `/proc/self/fd/N` (never through `..`), names only the kernel or root makes,
    are opened once, to append, before duscope opens anything else, and written through whatever
    they reach. One duscope was not started with is refused.
  - **Refused everywhere,** before anything is written: a block device; a raw disk, whose writes
    reach a disk or its flash (macOS's `/dev/rdiskN`; on Linux the raw driver's `/dev/raw/rawN`,
    SCSI generic `/dev/sgN` and MTD's `/dev/mtdN`); and another user's FIFO or regular file behind
    a symbolic link at FILE. A tape is not refused, as it is meant to be written, nor are `bsg`
    and NVMe generic devices, which take no write. On macOS, where `/dev` cannot be listed, a raw
    disk cannot be told apart, so every character device is refused. Any other open refused (a
    folder, a file that may not be written) fails the command.
  - **Refused in a shared folder too:** another user's FIFO, the folder owner's included; another
    user's regular file, unless the folder's owner owns it; and a character device behind a link,
    the user's own link included (a device root made there is written). So nobody else there gets
    a byte through a terminal, or through a FIFO that is not the user's own, whatever they put or
    swap at FILE.
  - **Not prevented:** someone who can make names beside FILE can keep the run waiting, or link
    FILE to the user's own FIFO. In a folder that is not shared but that others may write, they
    choose what FILE is, so a FIFO or a terminal of theirs, or any other character device but a
    raw disk, gets the output: root should not point `-o` into a folder others may write. Someone
    who may replace FILE there can hide a link to a third user's FIFO by swapping it during the
    open. Any link in a folder that is not shared, whoever made it, is judged by that folder: if
    it leads to another user's link in a shared one, that link can send the output to any
    character device but a raw disk (Linux's `fs.protected_symlinks` prevents this in `/tmp`, not
    in a 1770 group folder).
- **What the scans reveal.** Every path a scan measured, and its sizes and times, stays private
  to the user who ran the scan, and to the MCP clients that user starts `duscope mcp` for,
  within its `--roots`.
- **The machine.** No input makes duscope run code it does not ship or write outside its index
  directory and the outputs it is asked for, apart from the temporary sort file of a save and
  the index of a scan not kept ([Index files](#3-index-files)). The only programs it starts ask
  the system's file manager to show an entry, when a person presses `o` in the viewer: on macOS
  `open -R` with the entry's path, which reveals it and never opens it; on Linux `dbus-send`,
  which asks the file manager (`org.freedesktop.FileManager1`'s `ShowItems`) to show the entry's
  `file://` URI selected in its folder. Neither hands the entry or its folder to an opener, which
  would start its default application. Where the call fails or its program cannot start (on Linux
  no `dbus-send` installed, no session bus, no owner of the name or an error reply; on macOS
  `open -R` exiting with any failure, such as nothing at the path), nothing else is started: the
  viewer's key line shows the path of the folder holding the entry, to open by hand, each control
  character in it as its escape (`\x1b`), as names are shown. A path holding any character but
  ASCII letters, digits and `/._-+,:@%`, or longer than the line, is shown in single quotes
  (`'"'"'` for a quote), a longer one cut from the front inside them, the cut's mark (`…`, or `~`
  without UTF-8) inside them too, so that pasted into a shell it is one word and runs nothing a
  name in it holds. A backslash is shown doubled (`\\`), as in names: pasted, a path holding one,
  or a character shown as its escape, reads as the text shown, not as the path.
  Each untrusted input's memory and time are bounded by a fixed limit or by the size of the tree
  or saved scan it asked about, as [Limits on memory and time](#limits-on-memory-and-time) sets
  out.

### What is not protected

- **Anything the same user, or root, can do.** They can read the scans and the handle key, and
  run duscope with any flag.
- **A filesystem or kernel that misreports metadata.** duscope reports what it is told. A
  volume mounted with its owners ignored can show another user's FIFO or file as the user's
  own, so `-o`'s rules about another user's do not hold on it.
- **The build chain.** Release builds are reproducible and attested, which is how a build can
  be checked ([RELEASING.md](docs/RELEASING.md)), but this model does not cover the toolchain.

### Limits on memory and time

A fixed limit bounds what a client or a file can make duscope hold or do:

| Input | Limit |
| --- | --- |
| An MCP message | 1 MiB, 131,072 JSON values (every number, string, boolean, null, array and object, at any depth) and 65,536 JSON objects, each counted among the values too; a longer line is refused and skipped, and one holding more values or more objects is refused as it is read, keeping none of it. Parsed, a message holds more than its length while it lasts. An object takes a node of its own, about 630 bytes, twenty times a value's 32-byte slot, so that within the values alone objects of one member nested in one another had held about 80 MiB by the queue's measure of them; with at most half the values objects, no shape holds more than 44 MiB by that measure: objects of one member each holding a short string (`{"":"a"}`) hold about 43.5 MiB, and 43.94 MiB with one of the strings taking the rest of the line (`p5_mcp_04_no_shape_of_message_holds_more_than_44_mib`, in `crates/duscope-mcp/src/worker/tests.rs`, measures 19 shapes at the limits). One flat array holds 4 MiB of slots, where a line of 1 MiB of zeros had made one array of 16 MiB, which macOS's allocator kept once it was freed, so that 100 such lines, one after another, had taken the server to 1,056 MiB. A call's message is freed before its answer is written once its tool has returned (a call answered `deadline_exceeded` is answered first, and its message freed when its tool returns), so a sequence of messages at the limits, each answered before the next, keeps the server below 128 MiB resident, throughout and after: 64 of `{"":"a"}` peaked at 59 MiB on arm64 macOS, where it stayed, 64 of nested objects (chains of 100) at 52 MiB, and 192 of zeros, `{"":"a"}` and chains, at the limits and past them, at 63 MiB; on Linux x86_64 the same peaked at 53, 49 and 54 MiB with glibc, and at 70, 69 and 104 MiB with mimalloc, the allocator of the static musl builds in the Linux archives and `.deb`s, measured in a glibc build made to allocate with it (release builds, the resident set sampled every 20 ms, on machines busy with other work). With mimalloc the three shapes in turn hold more than any one of them: 101 to 104 MiB after 8 rounds of six, and 104 MiB after 128. The test `p5_mcp_04_a_sequence_of_large_messages_leaves_the_server_small` (`crates/duscope-mcp/tests/under_load.rs`) holds a debug build to that figure over those 192 messages, sampled every 10 ms within each. With a running call holding a message at the limits, a full queue and 64 more such messages parsed and answered busy, the server peaked below 192 MiB: at 132 to 137 MiB on arm64 macOS, at 129 to 133 MiB on Linux x86_64 with glibc and at 141 to 171 MiB with mimalloc, the most with `{"":0}` or chains (the same builds, the messages written as fast as the pipe took them and followed by 64 of 1 MiB refused past the limits; the running call's message and the 64 all `{"":"a"}`, or all `{"":0}`, or chains in the running call and `{"":"a"}` and chains in turn behind it; each case run two to five times); `p5_mcp_04_a_running_call_a_full_queue_and_busy_messages_leave_the_server_small`, in the same file, holds a debug build to 192 MiB. A tool call's `exclude` and `glob` arguments hold at most 1,024 globs and 64 KiB of glob text between them, counted before any is compiled, or the call fails with `usage`; an array of more than 1,024 globs is refused before its strings become the verb's arguments. Compiled, they are two sets of globs (below the table): at most 2 × 15 MiB, with about 6 MiB of the globs' own text and up to about 63 MiB more while they compile, about 100 MiB. With arguments of the costliest shapes measured the whole server peaked below 85 MiB (80.7 MiB with 1,024 runs of 64 `*`, refused at the set's limit); with the costliest call measured (`duscope_by_type` with a classes table and its arguments at their caps, below) in the running call, a full queue and another 1 MiB message being parsed, below 210 MiB |
| Requests waiting behind a running call | 64, holding 32 MiB between them once parsed, ids included; past either a request is answered "busy" and never runs |
| A path a client names | 4096 bytes, refused before anything resolves it, and again once resolved |
| What a tool call keeps open as it reads the tree | 4,096 directories, or a quarter of the soft descriptor limit when that is less, two for each directory `duscope_delete`'s plan holds to measure it counted; with that many kept, it closes them all and keeps what it opens next; a plan holds directories in at most half of it, and fails with `io_error` past that; no read opens a directory whose path is longer than 4,096 bytes, so a repository's files cannot make a call hold more |
| A running tool call | 10 minutes for `duscope_scan`, 30 seconds for the other tools, counted from before its arguments are checked. The answer comes at the deadline. A call stops at its globs, and `duscope_delete`'s plan at its next statement, row or group, once the call is cancelled, past its deadline or its client gone: one that reads a saved scan and has neither a glob to match nor a plan to make runs to its end, and the next call waits for it. A FIFO, a device or a symbolic link at the saved scan's path is refused unopened, and duscope waits 10 s at most for SQLite's open of it: on Linux a FIFO renamed in during that open costs the call the 10 s and leaves the open waiting on a thread, 1,024 of them at most in the process at once, past which every open of a saved scan is refused at once and the tools answer as if there were none (`scan_not_found`). Each statement the verb runs on the scan stops at the step budget under [Index files](#3-index-files), and a read that takes a statement for each page of a range of rows ends because each page starts past the one before (a row out of its page's range or order fails `index_corrupt` at that page), so the file cannot hold it for ever, but the verb's time is bounded only by the file's size: a verb makes more reads of a larger file. Once a call is stopped (past its deadline, cancelled, or its client gone) it matches none of its globs, or its configuration's, against another path, and builds no other row's path, so the next call waits for one match and for the rest of the rows, unmatched (under 1 s over 200,000 files, where a set of 700 globs had kept it waiting up to four minutes): in `duscope_top`, `duscope_stale` and `duscope_by_type`, a match of at most 4,096 bytes of path, as their `exclude` and `glob` match no longer path in a call (below the table); in a scan, for each of the walk's workers, a match of the deepest path it has reached, which grows only as the square root of the time, as it matches each directory on its way down; but workers that share a core each match on a share of it, so that each reaches less depth and its one match takes longer, about as the square root of the workers per core (more where the cores are of two speeds, as on the Mac measured): with `[excludes]` of one run of 34,000 `*`, a scan of one chain stopped at its 10-minute deadline had reached 32 KiB of path over 255-byte names (54 KiB over 751-byte names, APFS's longest), and 24 KiB on Linux x86_64, and one match of that path takes 10 s (16 s) on arm64 macOS and up to 21 s on Linux; with that glob, ending in `/` or not, and a chain of 255-byte names under every worker, the next call waits up to about 15 s (25 s over 751-byte names) at the default 16 workers on an 18-core arm64 Mac and 20 s (35 s) at a call's cap of 32 workers, and up to about 35 s at the default 12 workers on a 6-vCPU Linux x86_64 VM and 60 s at 32: the larger of the waits measured with that glob and with the costliest gitignore line an earlier duscope matched an `[excludes]` pattern ending in `/` by, whose one match took about as long. A glob ending in `/` matches a file it matches a second time, to tell which globs matched, and that match takes as long again (for that path, 10.1 to 10.5 s against 9.9 to 10.5 s on arm64 macOS, 9.9 to 10.0 s against 9.7 s on Linux x86_64), but a call stopped before that second match skips it, so the next call still waits for one match. Globs take time in proportion to the path they are matched against: that run of `*`, about 0.3 s for each KiB on arm64 macOS and 0.95 s on a busy Linux x86_64 host, so that in `duscope_by_type` it took the call to its 30 s deadline over 1,024 directories of 250-byte names; and a scan with `[excludes]` at its cap (1,024 globs of `{*a,*b}` nine times) took 39 s over 3,000 directories of 125-byte names full of `a` on arm64 macOS and 57 s on that Linux host, within its 10 minutes. The same globs ending in `/` take as long over directories and twice as long over files, each file they match being matched a second time: on a busier Mac, 46 s over those 3,000 directories with the `/` as without it, and 95 s over 3,000 files of those names against 47 s without it; on a 4-vCPU Linux x86_64 VM, 49 s over the directories either way, and 100 s over the files against 49 s. A directory's entries are matched one after another, so that about 18,000 such files in one directory take a scan to its 10-minute deadline on either system |
| SQL | 5 s by default, 60 s at most, and SQLite's heap capped at 256 MiB for the whole process. The answer comes by the deadline, or a quarter of a second after it, whatever the statement is doing. From the deadline on the statement is also interrupted, which SQLite looks for wherever it looks at the deadline and within some of its steps besides, so a statement SQLite can stop has ended by its answer, well within a tenth of a second of the deadline: over a saved scan whose pages lead back to one another, where only the interrupt stops the statement, at most 11 ms past it on arm64 macOS and 4 ms on Linux x86_64 (debug builds), and 14.8 ms on an 8-vCPU Linux x86_64 host with a busy loop on each vCPU beside it (a release build), in 20 runs each of the sandbox's test in `crates/duscope-core/src/query/sql/tests.rs`. A function's call under way, or the rest of a row's columns, runs to its end first: with one, the statement can run on after its answer for several minutes, up to about eight on arm64 macOS and fifteen on Linux x86_64 (the costliest statement found took 7.1 and 13.5 minutes in release builds), holding the memory it took. Over MCP every later call waits for it to end before its verb runs, since they would share that heap, each within its own deadline: one still waiting at its deadline, even a scan, is answered `deadline_exceeded`, saying it did not run. An answer takes at most 16 MiB as JSON writes it, counting its rows, its column names and the statement the envelope repeats, escaped text and base64 counted as written (a control character in six bytes, a BLOB's three bytes in four, a quote in two), or the statement is refused with `sql_denied`, before a row is read when the statement and the names alone pass it; each value also takes a 32-byte slot, for 10,000 rows of 100 columns at most. The envelope is written as it is serialized, to stdout or, past `--max-chars`, to its spill file, which holds those 16 MiB and the envelope's own fields, the scan and the warnings, which the scan bounds and this figure does not: the scan names up to 20 directories it left out, each path as long as the tree makes it, as a list's rows are. So one call holds SQLite's heap, the statement, names and rows (16 MiB and 32 MiB of slots at most) and a copy of the preview's rows, five at most. At the bound, a call of `query --sql` or `duscope_query` peaked at 153 MB resident (arm64 macOS), for 100 columns of a name of 99,000 bytes, which SQLite copies within its heap as it prepares the statement, over 10,000 rows of short strings; at 70 MB with short names |
| A tool's result | `--max-chars` (24,000 by default) UTF-16 code units of its JSON, which every tool declares as `maxResultSizeChars`: an envelope past `--max-chars` less 1,000 goes to a spill file, whatever the tool, and the short envelope in its place, its preview cut to fit, keeps within those; the text block holds at most 600 characters. An error is never spilled: past those, a failed `duscope_delete` leaves out its plan's last items, which the text block says (its `refused_path` message names the refused items by their place in `items`, so none is lost with them), and an error's message and hint are cut to fit. A `--max-chars` under about 2,000 cannot hold the short envelope itself |
| What a server's tools leave in the index directory | The newest 16 of its spill files, within 64 MiB together (the newest whatever its size: `duscope_query`'s holds 16 MiB of answer at most, another tool's the paths it lists, as long as the tree makes them), and the newest 8 of the scans its tools saved, a scan `duscope_scan`'s `max_age` hands back counting as saved then; the rest removed as it starts and after each call ([The MCP server](#the-mcp-server), Writes). So are the temporary file of a write that will not finish and the lock file beside it, once no process holds that lock file's lock and the writer's process id names no process here or they are a day old, as every save removes them first; and a SIGINT, SIGTERM or SIGHUP while a call's scan is saved stops the save, which removes its file, the call is answered `interrupted`, and the server ends |
| git's files, for `explain` | The caps under [The scanned tree](#4-the-scanned-tree) |
| A file a scan's options name (`--exclude-from`, `--ignore-from`, `[caches] extra`), which `rescan` reads again from a saved scan | 1 MiB each, and only a regular file: a FIFO, a device or a directory is refused unopened |
| A pattern in gitignore syntax: each line of an `--ignore-from` file, and each line of the ignore files `explain` reads (an `--exclude`, `--exclude-from` or `[excludes]` pattern is a glob, one ending in `/` included: the rows on a running tool call and on duscope's configuration in a tool call) | At most 8 `**` as git's matcher reads them ([docs/limits.md](docs/limits.md#fixed-limits-on-input) gives the count), a line of at most 4,096 bytes as written, and no class member `[` followed by `:` that opens no named class (`[[:]`, `[a[:digit]]`), the class read as the matcher reads it: each `**` may double the time one match takes, the rest of the pattern adds to it in proportion to its length, and such a `[:` makes the matcher read the rest of the pattern again from offsets that double each time. Past any of them a scan fails with `usage` before it reads the tree, and so does a `rescan` whose file now holds such a line, saving nothing; `explain`'s git lookup fails, which its answer reports as low confidence, and in a call says only that the file holds a pattern past these caps, the same for every line, cap and file. Within them, one match takes time in proportion to the path's length: over a path of 4,096 bytes, up to about 7 ms on arm64 macOS (an 18-core Mac) and 25 ms on Linux x86_64 (a 6-vCPU VM, whose times varied by up to 1.8 times with its host's load) for short lines of 8 `**`, and up to about 2 s and 8 s for the costliest lines of 4,096 bytes found, in a search of about a million shapes and a timing of each kind of class member with case folding and without, where a line of 800 KB, now refused, had taken 21 s and 58 s. A scan and `explain`'s lookup try their patterns one at a time, and a stopped call tries no more, so the next call waits for one match at most, of the path `explain` was given, of at most 4,096 bytes, so up to one match of the costliest accepted line, about 2 s on arm64 macOS and 8 s on Linux x86_64, where it had waited more than two minutes; a call's scan matches no pattern of this syntax. A line of 26 `**`, which had made the next call wait 35 s past that deadline on arm64 macOS and 110 s on Linux x86_64 when an `[excludes]` pattern ending in `/` was matched by these rules, is refused at once. An `[excludes]` pattern of 34 `**/` ending in `/`, as a glob, took under a millisecond to try against a path of 32 KiB, on arm64 macOS as on Linux x86_64 |
| duscope's configuration in an MCP tool call, and the files its `[classes] extra` and `[caches] extra` name | 1 MiB each, and only a regular file, opened without waiting and checked through its descriptor: a FIFO, a device or a directory is refused. A default configuration that is not a regular file is no configuration, as a missing one is; a `--config` that is not one fails the call. In a tool call a classes table's directory rules hold at most 1,024 path components and a caches table at most 1,024 names, each table at most 64 KiB of glob text; the configuration's `[excludes]` hold at most 1,024 globs and 64 KiB; and a call's scan runs at most 32 workers, whatever the configuration asks. Past a cap the call fails with `usage` before anything compiles. Compiled (below the table), a classes table is a glob for each component and a set of the rules' last components: at most 1,024 × 184 KiB + 15 MiB, about 270 MiB with the globs' text and their compiling; a caches table, a glob for each name and the set of them, the same; `[excludes]`, one set that each worker matches with caches of its own: at most 8 MiB + 32 × 7 MiB, about 300 MiB in all. One call can compile a classes table and its own arguments' globs: `duscope_by_type`, about 300 MiB. Measured with globs of the costliest shapes and names to match, the whole server peaked below 80 MiB with a classes table at its caps, below 85 MiB with a caches table at its caps, below 125 MiB with `[excludes]` at its cap and 32 workers, and below 110 MiB for `duscope_by_type` with a classes table and its arguments at their caps. A 1 MiB table, or 1 MiB of `[excludes]`, fails before anything compiles. From a shell none of these caps applies |
| An index file | The bounds under [Index files](#3-index-files): only a regular file, opened once, and duscope's wait for SQLite's open of it 10 s at most; each connection's schema checked before its first statement; refused where its blocks on disk hold fewer than an eighth of the pages it claims and its data fewer than half; statements of 4 KiB, a schema of 256 objects, pages of 4 KiB at least, strings of 4 KiB (1 MB in `scan_meta`, of 64 rows and 2 MiB at most, and in `scan_volumes`), and a name below the root of 1 KiB where a verb reads it. SQLite's heap is held to 256 MiB in the process: one read of a crafted file may take that much, and fails past it. The names a verb keeps take 32 MiB at most and those a read takes at once 4 MiB; a path it builds takes the depth times 1 KiB at most, names the file holds once each, where `export` counts the depth to which the rows' last ids nest, whatever their `depth` column says, and `top`, `stale`, `diff` and `caches` hold one for each row they list, `--limit` of them, not one for each row they find, `tree` and the viewer none to sort a directory's entries, and `clean`'s plan none for the directories the scan did not enter; `export` holds the row's text beside the path, a few times it: in CSV, for a path that is not UTF-8, about 8 times (the path as text, 3 bytes for each such byte, its base64, and the record), so the depth times 8 KiB, and about 4 and 5 times in QDirStat's format and NDJSON. Exporting a chain of 4,000 directories with 1 KiB names of the byte 0xff, each holding a file of a one-byte name, a saved scan of 5.9 MB whose deepest path is 4.1 MB, peaked at 44 MiB in CSV, 32 MiB in NDJSON and 27 MiB in QDirStat's format on arm64 macOS, and at 42 MiB in CSV on Linux x86_64 (release builds, the output to a byte counter; on Linux a build allocating with glibc, where the Linux archives and `.deb`s allocate with mimalloc). `scans --check` holds one path, and 1 MiB of paths and one path more waiting to be read; and a read that keeps every row, `rescan`'s of the scan it starts from included, counts no more bytes than the file holds, which lets what it keeps grow to several times the file. `explain --extents` (`--clones` is its former name) holds one path at a time too, a directory's and one name of at most 1 KiB, whatever the directory holds. Each read stops after 65,536 steps for each page the file is read as, 2^35 at most: its claim, up to 8 times the pages its blocks hold. Its time grows with that, times the seeks it makes, under the ceiling, not with the data the file holds |
| A compressed import, or one read from a pipe | 1 GiB once decompressed, and the tree the file holds in proportion to that: at most 8,388,608 entries, one for each 128 bytes of the cap (the root, every directory and file, and every entry the tool could not read count), and no directory more than 4,096 levels below the root, one for each 256 KiB of it. An import read from a pipe, or from anything else that is not a regular file (`import -` at the end of a pipe, a FIFO), is held to the same, gzipped or not: 1 GiB read, and that tree. Past any of them the input is refused with `usage` as it is read, and nothing is saved; the refusal hints at the export saved to a regular file not gzipped, which has no such limit (below the table), and leaves that choice to the person (`fixable_by` `user`), as such a file is held by its size alone. In every import, gzipped or not, a string of ncdu's or gdu's file is held to 4 KiB and one character as it is read, whatever its escapes, and one event of a `.gpscan` (a tag with its attributes, a comment, a text between tags) takes at most 2 MiB, an element's name at most 256 bytes, and an element passed over nests at most 4,096 deep. Within the limits the import holds less than 4.5 GiB: 40 to 300 bytes an entry by its shape with glibc's allocator, and with mimalloc, as the Linux archives allocate, up to about 350, or 420 where SQLite's sort runs in memory ([Index files](#3-index-files)), its name besides. The costliest trees measured, of 8,388,608 entries of about 120 bytes each in the file (directories each on a device of its own, and files each a hard link with its own extension and device), peaked at 2.9 GiB with glibc's allocator, at 3.33 GiB with mimalloc's giving back of freed memory turned off, as on a machine fast enough that none comes before the peak, and at 4.02 GiB with that and the sort in memory, 10% under the bound; 8,388,608 files 4,096 levels down, each with its own extension, at 1.9 GiB with glibc's. A gzipped file of 2 MB that decompresses to a chain of 71.6 million directories, which had made the import hold 3 GiB within 10 s and was stopped there (some 15 GiB at its end), is refused at once, holding 11 MiB; so is that chain decompressed into `import -` through a pipe, holding 12 MiB, which had held 3 GiB within 12 s and was stopped there; and so is a `.gpscan` holding a 1 GiB attribute, which had held 2 GiB. A gzipped `.gpscan` of 1 MB nesting 512 elements, each named by 2 MB, which had held 1 GiB in their names, is refused at the first, holding 12 MiB. A name of 1 GiB of `\u` escapes of lone surrogates, from a 1.6 MB gzip, had held 519 MiB in one string; it is refused holding 11 MiB, read to its end in 8 s. The time hard links take grows with their depth, and only the limits bound it: at them, 8.4 million hard links spread over 128 chains of directories 4,096 levels deep, each file linked from every chain, took up to 12.6 minutes (8.0 and 12.6 in two runs, by the host's load; 8.4 million links to one file 4,096 levels down, 5 minutes), and Ctrl-C waits for that count: sent 2 minutes in, it ended the import 6 minutes later, saving nothing. All measured on Linux x86_64 with release builds, each import under a memory limit (a `systemd-run --scope` with `MemoryMax`, or a watchdog), its peak the resident set; mimalloc's figures with the build described below the table, for a file not gzipped |

**Globs in a tool call.** duscope compiles each glob it matches with the regex crate, which counts
what it builds and holds each part to a limit; the figures in the table are those limits times the
caps' counts. Every glob, alone or in a set, is a regex `RegexSet`, which regex builds without a
bounded backtracker and without capture slots; but a set whose every glob is a literal extension
(`*.log`, `**/*.rs`) is matched by the extension, as globset matches it, with no automaton and no
cache. In a tool call a glob matched on its own holds at most 16 KiB of automaton in each of two
directions and, for each thread matching it, a lazy DFA cache of at most 32 KiB in each direction,
which the cache's growing vectors can take to twice that, and a `PikeVM` cache of at most 1.5 times
one automaton: 32 KiB + 128 KiB + 24 KiB = 184 KiB. A set of globs holds 2 × 4 MiB of automata and,
for each thread, 2 × 256 KiB of caches (twice that resident) and 6 MiB: 8 MiB + 7 MiB = 15 MiB for
one thread. A glob's text costs under 100 bytes a byte once compiled (globset's tokens and its
regex), and up to about 0.9 KiB a byte and 5 KiB a glob more while a set's regexes are parsed, freed
once the set is compiled: regex parses every glob of a set before it applies its size limit (both
measured, the second over every shape above). At 64 KiB and 1,024 globs that is about 6 MiB once
compiled and 63 MiB while compiling. A glob whose braces nest more than 80 deep is refused before
it is built, from a shell as in a call: the regex parser nests at most 250 levels, and a brace is up
to three of them (its group, its alternation, and the branch the next brace sits in), so every glob
within 80 compiles and the deepest shapes stop compiling at 82; one nested a few thousand deep
overflowed the stack as it was parsed. In a tool call the `exclude` and `glob` of `duscope_top`,
`duscope_stale` and `duscope_by_type` match no path longer than 4,096 bytes, the most a call may
name, though a call's own scan records longer ones: such a row matches neither, so `exclude` keeps
it unless a directory above it within the limit is excluded, and `glob` leaves it out; nothing
warns of it. The configuration's `[excludes]` match every path of a call's scan, as of a shell's.
Each bound is above what the server holds on its own, about 16 MiB idle. The measured figures are the whole server's peak, on
arm64 macOS and on Linux x86_64 with release builds, each stated above the higher of the two.

Other costs are bounded only by what the user asks duscope to read, and by decision no fixed limit
applies:

- **A scan** takes memory and time that grow with the tree: no limit on its entries or its depth.
  Its memory grows in proportion to the depth, as each directory on the way down holds its name,
  not its path: a chain of 3,000 directories peaked at 11.7 MB, 1.6 MB more than a scan of an
  empty directory (arm64 macOS). Its time grows with the depth on Linux and faster on macOS, and
  nothing bounds it but the tree: duscope reads a tree deeper than `PATH_MAX` whole, past the descriptors it keeps open
  too (it then opens a directory by the names below the nearest directory it holds, in pieces
  shorter than `PATH_MAX`, each checked), so only a cap on depth could bound
  the time of a deep chain, and by decision there is none. A chain of 20,000 directories, each
  opened by its name in its parent, took 36 s on macOS; at 3,000 levels a walker that builds no
  paths took as long as duscope, so on macOS that time is the kernel's for each open of a deep
  directory. On Linux such an open takes about as long at any depth, and duscope's own test of
  each directory for a bind mount's cycle nearly so: it compares the directory one by one with
  those nearest the root, and finds a deeper one by its device, inode and depth, looking at a
  number of directories that grows with the logarithm of the depth. There a chain's time grows
  with its depth, as `du -s`'s does.
  Past the descriptors it keeps, each open looks up every name below the nearest directory it
  holds: a comb of 2,600 levels with two more directories beside each (7,801 in all) took 8.4 s
  on one thread, which reaches past them, and 3.6 s on 16 (arm64 macOS).
- **A removal** (`clean --permanent`) takes memory in proportion to the depth, and to the
  entries of the directories it is in: for each directory on its way down it holds a
  descriptor, the directory's name and the names in it left to remove, never a path, and it
  builds a path from the names only to report one, or on Linux to look one up in the mount table
  where nothing else tells a mount point. A chain of 3,000 directories of 100-byte names raised
  its peak by 1.1 MiB (a release build, arm64 macOS). The descriptors, one a level, bound the depth
  it can remove: the limit is raised as for a scan, and past it the removal stops with
  `io_error`, what it removed before staying removed.
- **A query or a verb on a saved scan** takes time and memory that grow with the scan. No single
  statement run on the file passes its step budget ([Index files](#3-index-files)), and once one
  has met it every later statement on the file fails at once, but a crafted file can stop each
  statement just short of it, so the most a file can cost a verb, or an MCP call, is the statements
  it runs times the budget. An incremental `rescan` (macOS) also waits, outside that budget, for
  the system's history of the volumes the scan entered: 30 s at most in all by default, or
  twice the saved scan's own duration where that is less; under `--incremental`, 30 s for each
  place the scan entered a volume, of which it replays 64 a volume and 256 in all, about two
  hours at most. Ctrl-C ends it. The budget is 65,536 steps for each page the file is read as,
  and 2^35 at most. A file whose blocks on disk hold fewer than an eighth of the pages it claims,
  and whose data fill fewer than half of them (a sparse file, whose length claims pages it does
  not hold), is refused as it opens. One whose blocks hold more is read with its claim, up to 8
  times the pages its blocks hold, and one whose data fill half or more, with the larger of 8
  pages for each page its blocks hold and the pages its data fill, never more than it claims
  ([Index files](#3-index-files)): its time grows with the pages it is read as, which can be 8
  times the data it holds, not with the data held. At the 80 million
  steps a second measured on one core of an Apple M5 Pro (a file holding the 16,384 pages it
  claims, whose pages lead back to one another, read by `by-type` to its budget of 2^30 steps
  in 13.7 s, the median of five runs), that is 3.4 s a read for a file read as 16 MiB, 13.7 s
  for one read as 64 MiB, and 7 minutes, the ceiling, from 2 GiB on; under load from other work
  the review measured 57 to 67 million steps a second, 9 to 10 minutes at the ceiling. A verb's
  reads grow with what it walks: on a small scan `stale` made 14 and `summary` 16, and on the
  bench scan T2 (1 million entries) `summary` 18, `by-type` 62, `top` 96 and `caches` 262, so a
  file of T2's size (92 MB) could keep `top` half an hour and `caches` more than an hour.
  `by-type`'s can grow with the files of one size too: it made 758 over 40,000 of them in 40
  directories, each inside the last.
  A seek also copies whole an index key too long for its page, in one step the budget does not
  count, up to SQLite's heap limit: a file holding 64 MiB of data behind one such key in
  `dirs_parent_name` makes every seek that meets it copy 64 MiB, and `top --depth 3` over its
  2,040 directories took 13.5 s; a key past 256 MiB fails the read.
  An MCP call answers at its deadline and the verb runs on to its end, the calls behind it
  waiting. A planted file from the review (86 KB on disk, claiming 16 TiB, named to be opened
  first) is refused as it opens: `top` and the MCP server's `duscope_top` answer from the honest
  scan as they do without it, in 0.02 s.
- **An import of a regular file not gzipped** is held to that file's size: no limit applies to
  its entries or its depth, so a tree larger than the limits of a gzipped file (the table above)
  imports from its file decompressed. (A pipe, or anything else that is not a regular file, has
  no size, and is held to the limits of a gzipped file.) What the import holds grows with the
  file: at most 23 times its size and 18 MiB, on arm64 macOS and on Linux x86_64, whether it
  allocates with mimalloc, as the Linux archives and `.deb`s do, or with glibc's allocator, as
  `cargo install duscope` builds it on a glibc system, and whether SQLite sorts the index's keys
  through its temporary file or, where it cannot write one, in memory
  ([Index files](#3-index-files)). The sort in memory is what sets the bound: with it the import
  holds up to about 150 MiB more at 33 MB. The bound lies above the most measured where it is
  costliest: on macOS, a release build with the system's allocator, by 5% or more (the highest
  of up to 80 runs of a file, whose peak varies by up to 14 MiB from run to run); on Linux by
  6.9% or more with mimalloc's giving back of freed memory turned off
  (`MIMALLOC_PURGE_DELAY=-1`), as on a machine fast enough that none comes before the peak, by
  16% or more with mimalloc as it runs, and by 27% or more with glibc (the highest of up to 15
  runs of a file). Through the sort file the margins are 17% or more on macOS and 24% or more on
  Linux, with either allocator. mimalloc gives freed memory back to the system after a delay, so
  its peak varies with how fast the import runs (116 to 140 MiB for one file of 8.2 MB). That is
  a file of entries each with its own extension, the shortest extensions first (the 39 of one
  character, then those of two, three, four and five: 15 to 19 bytes an entry in ncdu's format),
  just past seven eighths of a power of two of them, where the table of extensions the index's
  writer keeps doubles, holding its old buckets and the new at once: 549 MiB for 33 MB on macOS
  (17.4 times), and on Linux 469 MiB with glibc (14.9 times, and 10 times one entry fewer) and
  429 MiB with mimalloc; 1.8 GiB for 137 MB on Linux with glibc (14.2 times). With the sort in
  memory, 701 MiB for 33 MB on macOS (22.3 times), and on Linux with mimalloc's giving back off
  618 MiB for 33 MB and 99.7 MiB for 4.1 MB (25.7 times). A small file holds more for its size,
  11 to 13 MiB being the import's own: for 2 MB, through the sort file, up to 51 MiB on macOS,
  and on Linux 46.6 MiB with mimalloc and 39 MiB with glibc; with the sort in memory up to
  54 MiB on macOS and 50 MiB on Linux. A chain of directories holds about 11 to 13 times its
  size (for 4 million levels of 15 bytes, 748 MiB on macOS, and on Linux 649 MiB with glibc,
  164 bytes a level, 622 MiB with mimalloc and 762 MiB with its giving back off), and up to
  16.8 times with the sort in memory (on Linux, mimalloc with its giving back off: 962 MiB with a
  build for musl, 943 MiB with the build described below). All
  measured with release builds, `duscope import FILE --json --max-chars 0` reading the file by
  path, the peak the import's resident set as `wait4` reports it; on Linux, mimalloc's figures
  with a build of the same code for glibc's target that allocates with mimalloc, compiled as the
  archives' is, its SQLite allocating with glibc's allocator where theirs has musl's, so that
  what SQLite holds (its page cache of about 2 MB, and with the sort in memory the keys it
  sorts) is glibc's figure, not the archives'. A build for musl, as the archives are (without
  the dependency list they embed), measured the same way, held 0.86 to 1.04 times what that build
  held on each file, and the bound lies above its most by 7.2% or more with mimalloc's giving
  back off (99.4 MiB for 4.1 MB, with the sort in memory) and by 26% or more as it runs;
  gzipped, its costliest tree held 4.05 GiB with the giving back off and the sort in memory, 10%
  under 4.5 GiB. Not measured: Linux on aarch64; macOS on Intel.
- **The files a person names for duscope's settings** (the configuration file, `--classes`
  and `[classes] extra`, `--theme`) are read whole from a shell, by path, as the person's other
  programs read theirs: the user's own, which no saved scan names. In an MCP tool call the
  configuration may lie within the server's roots (under `--roots ~`, the documented recipe,
  or a `--config` in a root), and is then the client's, which a client that can write there
  may have written, linked anywhere or made a FIFO. A tool call reads it, and the files its
  `[classes] extra` and `[caches] extra` name, under the bounds in the table above and the rule
  under [The MCP server](#the-mcp-server). From a shell nothing changes: a FIFO a client put at
  the configuration holds the person's own `duscope` commands until something writes to it,
  as a client that can write the configuration can write the person's shell startup files too.

  duscope knows a root by its directory's device and inode, however a path reaches it, so a
  file under another spelling of a root (macOS's `/System/Volumes/Data`, a bind mount at or
  above it, another case) lies within it. It cannot know a file within the roots that the
  person has also linked by a hard link, bind-mounted below a root, or mounted a second time,
  and it reads such a file as the person's own. Do not hard-link or bind-mount your git or
  duscope configuration, or your ignore file, into a directory you serve; and remember that a
  client that can write your git configuration can make git run its commands
  (`core.fsmonitor`, `core.hooksPath`) the next time you run git.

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
  process shares. The answer, its rows, column names and the statement it repeats, takes at
  most 16 MiB as JSON writes it, escaped text and base64 counted as written, past which the
  statement is refused (`sql_denied`). SQLite looks at the deadline wherever the statement's
  program loops, within a row too, but it cannot stop one function's call, nor a row whose
  columns are computed without a loop. So the statement runs on a thread of its own, which its
  answer does not wait for past the deadline; from the deadline on it is interrupted, which
  SQLite also looks for within steps the deadline does not reach, so that what SQLite can stop
  has ended by the answer, within a tenth of a second of the deadline as measured (the SQL row
  of the table above); and the functions whose time grows with the product of their arguments'
  lengths are duscope's own, which stop at the deadline or do not start past it. A function's
  call under way still runs to its end, so a statement can run on after its answer for several
  minutes, up to about eight on arm64 macOS and fifteen on Linux x86_64 as measured there. Over
  MCP no later call's verb runs until it has ended, and each call waits for it within its own
  deadline, so a call behind it, even a scan, can be answered `deadline_exceeded` without having
  run.
- **Whole scans:** a statement reads a whole scan, so over MCP `duscope_query` and
  `duscope_schema` read only a scan whose root is a root or lies under one, and that followed
  no symbolic link unless `/` is among the roots.
- **`scan_meta` over MCP:** a scan's `options` name the files it read its excludes from
  (`--exclude-from`, `--ignore-from`, `[caches] extra`), and its `root_as_given` is the root as a
  person typed it, through a link or relative to a directory, and either may lie outside the
  roots. So a statement in a tool call reads no `scan_meta`: one that does is refused with
  `sql_denied`. A server with `/` among its roots, alone or beside others, has nothing outside
  them, and reads it.
- **Fuzzing:** `fuzz/fuzz_targets/sql.rs` fuzzes the sandbox.

#### 2. Agent paths and handles

An agent names paths through the MCP server's tools. A tool writes only to the index directory,
with one exception a person opts into: a server started with `--allow-delete` offers
`duscope_delete`. What the tools write there is bounded by the server: of its spilled
envelopes it keeps the newest 16 within 64 MiB, and of the scans `duscope_scan` saved, the
newest 8 ([The MCP server](#the-mcp-server), Writes).

- **Handles.** `explain --json` and the `duscope_explain` tool return a handle: an HMAC-SHA256
  tag over the path, its device and inode, its size on disk, the scan, and an expiry fifteen
  minutes on.
  - **The key** is 32 random bytes in `handle.key` in the index directory, mode 0600: the one
    `--index-dir`, `DUSCOPE_INDEX_DIR` or the configuration names, if any, so a handle holds
    only for a `clean` that uses the index directory of the `explain` that made it.
  - **A key that cannot be trusted** issues no handle: a symbolic link in its place, another
    user's key, or one others may read. A warning says why.
  - **Checking a handle:** the tag is compared in constant time before anything in the
    handle is read.
  - **Rejection:** a handle that was changed or has expired is refused, with `handle_invalid`
    or `handle_expired`.
  - **What it names:** `duscope_explain`'s handle names the path the server bound and the
    device and inode of the entry found there through descriptors (below), read again after
    the facts, so no handle names or identifies an object outside the roots.
    `duscope_delete` checks the handle's path against the roots again, and `clean` refuses an
    entry whose device and inode are no longer the handle's.
- **Paths.** The server's `--roots` are canonicalised when it starts, and each path an agent
  supplies goes through one check (`crates/duscope-mcp/src/roots.rs`).
  - A path holding a `..` component is refused. A relative path is read from the root of the
    scan the call names, and refused when it names none.
  - The rest is walked from `/` one part at a time: each directory opened relative to the one
    above without following a link, and each symbolic link read where it lies (`readlinkat`),
    never followed, its target's parts walked in its place. A part that is not a link must lie
    under a root, above one, or on the way to one as the person gave it (`--roots ~/proj`,
    where `~/proj` is a link; for a relative root such as `--roots .`, also the way `$PWD`
    names the working directory by, where it does). At the first part that does not, the path
    is refused with `refused_path`, before anything below that part is looked at, so what
    decides a refusal is read in those directories alone. A path is read when it ends under a
    root. On macOS each part is read in the spelling the volume stores, so a directory above a
    root may be named in another case or Unicode form where the volume compares names without
    them; on Linux a name is taken as given, and such a directory in another case is refused.
  - So a link inside a root that leads out of it is refused, and so is every path below it;
    `duscope_explain` alone takes a link in a root, wherever it leads, as its path's last
    part, and describes the link itself from its own lstat, reading nothing it leads to. A
    path may lead into a root and still be refused for what it passes: a link outside the roots that leads to a root or
    into one, unless it lies directly in a directory above a root or on the way to one as
    given; a link in a root that goes out and comes back in (an `npm link`). Giving the root in
    that spelling as well makes such a path readable: a root given twice is kept once, and each
    spelling adds its way. A link to a directory below a root is no spelling of the root: given
    too, it lies under the root and is dropped as the server starts, so a tool called without a
    path reads the outer root, and `duscope_delete` refuses to move either.
  - A part that does not exist (a file deleted since the scan), a symbolic link the system
    would not follow (to nothing, in a loop, or past the links the system follows in one path,
    32 on macOS and 40 on Linux), and a file where the path goes on below it, end what is looked
    at. The path is read as written from the deepest of its own parts that resolved, a link to
    such a file not being one; the parts left, of the path and of the links' targets, are held
    to the roots by name, a `..` taking off the name before it. So a link out is refused
    whether or not what it leads to exists, and past the link limit a path is read as written,
    whatever the last link leads to.
  - **One resolution.** The path is resolved once, by that check. The verb a tool runs reads
    the path as the check resolved it and never resolves it again, so a directory on the way
    that becomes a symbolic link after the check leads the verb nowhere else.
  - **Reads of the tree go through descriptors.** Where a tool reads the tree itself rather
    than a saved scan, each directory on the way is opened from `/` one name at a time without
    following a link, once per call, within its bound, and the entry is read without following
    one: `duscope_explain`'s facts and handle, `duscope_schema`'s entry, `duscope_delete`'s
    items, and, beside any tool's path, the cache markers, `CACHEDIR.TAG` and every one of git's
    files. A directory on the way that has become a link or a file fails the
    call with `path_changed`, or leaves the fact it would have given unread; nothing past it is
    read. One that is gone reads as nothing there. A call keeps the directories it opens within
    the bound under [Limits on memory and time](#limits-on-memory-and-time); when it keeps that
    many it closes them all and keeps what it opens next, so a read below what it keeps opens
    the directories between again, the same way. A low descriptor limit costs the reads of one
    path time, not the answer: `duscope_explain`'s reads of a directory 2,008 levels down take
    6 s under a limit of 64 descriptors and 0.3 s under 4,096 (`docs/limits.md`). A
    `duscope_delete` plan of many deep items pays it for each item: 100 file items in one
    directory 2,011 levels down take 2.4 s under the default limit, 26 s under a hard limit of
    1,024 and 95 s under 256, near and past the call's 30 s (`deadline_exceeded`), where a plan
    of 10 of them takes 2.6 s and 9.6 s; 100 file items each at the bottom of its own branch
    2,011 levels deep take 8.3 s, 36 s and 151 s, and a plan of 10 of them 3.2 s and 14 s. Once
    a call is cancelled or past its deadline, its reads through descriptors open nothing more,
    git's files included.
  - **The plan judges what it read.** `duscope_delete`'s plan judges each item by that one read
    and reads nothing of it by path after: whether it is a mount point, through the descriptor
    of the directory it was read in, whether its volume is read-only, through that descriptor
    or the item's own (`fstatvfs`), and whether it lies under another item, from the
    directories above it read through the same descent.
  - **Scans of the bound directory.** `duscope_scan` opens the bound directory that way and
    hands the descriptor to its walk, which lists that directory and reads its entry and its
    volume through it: whatever the path leads to by then, the walk reads the directory that
    was bound. Below it, the walk reads each directory and each volume it enters as every walk
    does ([The scanned tree](#4-the-scanned-tree)): relative to
    its parent's descriptor, or past the descriptors it keeps open by the names below the
    nearest directory it holds, and only when it is the directory its parent listed. The saved
    scan's root is the bound path, so the server never saves a scan its roots
    hide. `duscope_delete`'s plan holds and walks each directory it measures the same way. A
    directory it cannot hold fails the plan with its cause: `path_changed` only where the
    directory is gone, no longer a directory or another one; `permission_denied` where it may
    be searched but not listed; `io_error` otherwise.
- **Saved scans.** A client names a saved scan by its id, a prefix of it or `latest`, never by an
  index file, so it cannot reach `--trust`. A page's `cursor` names the scan it pages, and a
  client can write one itself, so a cursor pages only a saved scan the roots show, named by its
  whole id, as the server wrote it; any other cursor, a prefix of an id among them, is refused
  with `invalid_cursor`, the same refusal whatever it names.
  - A saved scan whose root lies outside every root is invisible to it, by any route:
    `scan_not_found`. So is a scan taken with `--follow-symlinks`, wherever its root lies:
    below a link within its root it holds the tree the link led to, which the roots may not
    hold, and its options, which record the flag for a scan duscope took, are all that tells. A
    scan whose options cannot be read is taken to have followed links. `duscope_scans` does not
    list either. A server with `/` among its roots has nothing outside them, and reads both as
    any other.
    With no scan named, or `latest`, the server takes the scan a command line's `latest` would
    take, by the same order and rules, from the saved scans the roots show; when none of them
    holds the path, a tool that reads a saved scan answers `scan_not_found` (`duscope_explain`
    then answers from the entry itself).
  - A scan the user imports (`duscope import`) is read as its root says, whatever the tool that
    made it measured. An import records no `--follow-symlinks`: an export of a scan that followed
    links, imported again, or another tool's export of a tree it read through links, is listed
    and read as any scan of its root, the trees the links led to included. No tool imports; only
    the user's own `import` makes one. An import's root is saved without `.` or `..`, resolved by
    name (`<root>/a/../b` is saved as `<root>/b`), and judged by that name.
  - A saved scan whose root lies above a root is read at that root, as `--under` reads a
    subtree. Its rows stop at the root; the result's `scan` block still names the scan's own
    root and its totals.
  - A result's `scan` block gives the root as the person typed it (`root_as_given`) only where
    the server would serve that spelling as a path a client sent and read the scan's root by
    it: absolute and without `..`, walked from `/` one part at a time as a client's path is,
    and ending at that root. Any other is given as the scan's `root`: every relative spelling
    and every one with `..`, one through a directory the walk refuses (a link elsewhere that
    leads to the root, or a link out of the roots and back in), and one that no longer leads to
    the root, such as one through a link removed since, whose parts after it would name entries
    of the directory it led to. With `/` among the roots, every spelling is given.
  - These hold for a client that cannot write the user's index directory. One that can could put
    another file at a saved scan's name between the server's check of it and the verb's open,
    and the verb would read that file in its place: another saved scan, of a tree outside every
    root, which `duscope_query` would answer over whole and the other tools at the path asked;
    or a file that is no saved scan, whose refusal quotes the names of its tables and columns
    and the strings of its `scan_meta`. Such a client can read the user's saved scans, and those
    files, directly.
- **Deletes.** `clean` acts on the paths a person names and on handles that verify (`--from`).
  - It is a dry run unless `--yes` is given or a person at a terminal types `yes` when it asks.
  - It moves entries to the trash by default. It refuses an entry that is a mount point, and a
    folder that holds one or whose mounts the system cannot tell, since a move would take the
    mounted volume into the trash with it; the mount table is read again just before each move.
    That read finds a mount by its path: a program that may write in any directory on the entry's
    path, however far above it, can rename the next one on that path while the table is read, and a
    volume mounted in the folder is then missed and goes to the trash with it, still mounted
    ([limits.md](docs/limits.md#inside-a-folder-clean-checks-what-it-reads-not-the-plan)).
  - The plan and the move, like `--permanent`, reach an entry's directory from `/` one name at
    a time without following a link, and read the entry through that directory's descriptor. A
    link found on the way is `path_changed`, and an entry is moved only when its device and
    inode are still what the plan saw.
  - On Linux the entry is renamed out of that directory through its descriptor, never over an
    entry already in the trash. An entry off the home trash's filesystem goes to its volume's own
    trash, reached through descriptors from the highest directory on that way that is on the
    entry's volume, and used only when it and its `files` and `info` are the user's and no one
    else may write them
    ([limits.md](docs/limits.md#a-volumes-own-trash-linux)). What was moved and proves to be another entry is moved back the
    same way. When it "could not be moved back", the message says to look in the trash, which lists
    it under the item's path. No message about the trash names a path in it, or where its volume
    is mounted: an MCP client's roots need not hold either.
  - On macOS `NSFileManager` moves the entry, and it takes a path. The path it is given names the
    directory held open by its device and inode (`/.vol/<device>/<inode>`), not the directories
    on the way to it; what can still lead the move elsewhere is in
    [limits.md](docs/limits.md#the-trash-takes-an-item-by-its-folders-id-macos). After the move
    the planned entry is looked up by its own id where `NSFileManager` says it put what it moved.
    When it is not found there, nothing is moved back out of the trash, whose folders duscope does
    not hold, and the answer is a failure (`io_error`) that says to look in the trash. A volume
    that cannot name a directory so (FAT32, exFAT, UDF) keeps its entries (`trash_unavailable`);
    none is moved by its own path instead. So does a folder iCloud keeps in sync (iCloud Drive, and
    Desktop and Documents in iCloud), which that name would take its entries out of, and another
    file provider's where macOS names that provider's own Trash for its entries
    ([limits.md](docs/limits.md#items-icloud-keeps-in-sync-stay-where-they-are-macos)).
  - The exception, on Linux: where `renameat2` refuses `RENAME_NOREPLACE` (`EINVAL`, `EOPNOTSUPP`),
    as on NFS, 9p and Ceph and on a FUSE filesystem whose server does not offer it (NTFS through
    ntfs-3g among them), or is missing (`ENOSYS`, before Linux 3.15), the name is first looked for
    (`lstat`) and the entry renamed with a plain `renameat` when nothing is there, as `mv -n` does.
    An entry another program makes under that name in between is replaced: in the trash on the way
    in, and at the item's own name when what was moved proves to be another entry and is moved
    back. Only a program writing in that same directory at that moment can bring this about.
  - `--permanent` deletes through `openat`, `O_NOFOLLOW` and `unlinkat`, after checking that the
    entry's device and inode are still what the plan saw (a handle's, for an item named by one).
    `unlinkat` takes a name: a program that may write in the directory that holds an entry can put
    another under that name between the check and the removal, which deletes that one: a file or a
    link, or an empty folder in the place of one just emptied. A folder with more than one hard
    link, which would be emptied under each, is refused
    ([limits.md](docs/limits.md#inside-a-folder-clean-checks-what-it-reads-not-the-plan)).
  - Through `duscope_delete`, each item names its path beside its handle, and the whole call is
    refused before anything is planned unless every path is its handle's, byte for byte: a
    handle is opaque, and the path is what the person approving the call reads. A handle whose
    path is not UTF-8, which no argument can spell, is refused.
  - Over MCP, the person who says yes is the client's approval prompt. The tool asks the client
    to have a person confirm each call (`_meta["anthropic/requiresUserInteraction"]`), and its
    description and dry run tell the agent to show the plan to the person and to call again with
    `dry_run: false` only on their explicit yes; but duscope cannot tell whether anyone answered.
    A client that does not ask, or approves the tool by itself, removes that check. Whether a
    given client asks has not been observed in a test environment. Under a tool call no hint
    names `--permanent` or `--skip-refused`, which the tool does not offer: an entry on a volume
    without a Trash the tool can use is left to the person.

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
  - The refusal holds for a link that is there when duscope looks. Someone else who can write in
    the index directory, or in a directory above it, can swap `scans`, or that directory, for a
    link after the look and before a saved scan is opened, and duscope then reads the scan the
    link leads to, under every check a connection to a saved scan gets: no more than a scan they
    planted in `scans` would do.
  - A save writes the file it made (`crates/duscope-core/src/index/writer.rs`). duscope opens
    `scans` once, without following a link or waiting on a FIFO, and through that creates the
    temporary file, removes it after a failed save, only while it is still the file it made, and
    syncs the folder after a good one. On macOS SQLite opens that file by its descriptor,
    whatever its name holds by then. On Linux, where SQLite would turn the descriptor back into
    the path, it opens the path, under the index directory made canonical, refuses a link at any
    component and never makes the file itself; duscope waits 10 s at most for it, looks that the
    name still holds the file it made before SQLite runs a statement, and waits 10 s at most
    again for SQLite's setup of the file, whose first statement looks for a journal beside it.
    On both, just before the rename, the name must hold that file, with the scan in it. A save
    that finds anything else fails, `index_write_failed`. Before it makes the temporary file the
    save makes a lock file beside it, the temporary file's name with `.lock` after, made as the
    temporary file is, and holds an exclusive lock (`flock`) on it until the temporary file is
    renamed or removed; SQLite never opens the lock file, and the system lets go of the lock when
    the process ends, however it ends. Every save first removes, as `scans --prune` does, the
    files of a write whose lock no process holds (a lock refused with `EACCES`, as a Linux SMB
    mount refuses one another holds, is held), once the writer's process id names no process
    here or they are more than a day old: the temporary file first, then its lock file. Where
    the lock is not had, or holds only on the system that took it (a filesystem that takes no
    locks, an NFS mount with `nolock` or with `local_lock=flock` or `all`, a CIFS mount with
    `nobrl`, a macOS mount with `locallocks`, a FUSE filesystem without lock support), the id
    and the age alone decide: a save on another system sharing the directory, or, where the lock
    is not had, one in another PID namespace, takes a writer whose id names no process there for
    gone and removes its files, which fails that save.
  - What someone else who can write in the index directory can still do to a save:
    - On either system, make it fail; and, in the instant between its last look and the rename,
      put a file of their own at the temporary name, which is then saved under the scan's name
      in its place, as one they put there after the rename would be.
    - On macOS, put a `scans` folder of their own in the place of duscope's, with an access list
      that the files made in it inherit, and so read the scans saved there, 0600 as they are.
    - On Linux, put a FIFO at the temporary name in the instant before SQLite opens it, which
      could hold the save 10 s at that open, after which it fails; and have another file there
      for the instant of that open alone, with duscope's own back before the look. SQLite could
      then write into that file: the scan, for them to read, or what a journal they put beside
      it holds; or a FIFO put at that journal's name could hold the save 10 s more, at its
      setup, after which it fails. Where that file is a hard link to one of the user's own, the
      user's file is what it could write; most distributions have Linux refuse such a link to
      another's file that the one making it cannot both read and write
      (`fs.protected_hardlinks`).
  - Someone who can write in a directory above the index directory can make the index directory
    itself a link, and a save then goes where it leads, as it does for a person who made it one.
    Keep the index directory private (0700, as duscope makes it), in directories no one else can
    write to.
- **The bounds a saved scan is read within.** Each is held by the code named, in
  `crates/duscope-core/src/index/reader.rs` unless another file is named; the items below give
  the detail.
  - **Open.** Only a regular file, opened once, without waiting: `open_regular`
    (`crates/duscope-walk/src/platform/posix/data.rs`) refuses a FIFO, a device or a symbolic
    link at the path unopened, opens the file `O_NONBLOCK`, and checks the open file again, so
    a FIFO swapped in between is refused, not waited on. The step budget is drawn from that open
    file (`Budget::install`). SQLite then opens the scan on a thread of its own, and duscope
    waits 10 s at most for it (`connect_held`, `OPEN_DEADLINE`).
    - On macOS SQLite reads that same open file, named `/dev/fd/N` (`descriptor_path`),
      whatever the path names by then, or the scan is refused. macOS fails a lookup of that name
      for a moment while another process looks up its own descriptor of the same number, so the
      name is asked again, and SQLite's open of it tried again, 64 times at most (`NAME_TRIES`).
      A name that still fails, or that reports another file than the one checked (its type or
      its inode), refuses the scan `index_corrupt`: SQLite is never handed the path.
    - On Linux SQLite would turn `/dev/fd/N` back into the path, so it is handed the path, its
      directory made canonical first (`sqlite_name`), with links refused at every component
      (`SQLITE_OPEN_NOFOLLOW`): a symbolic link put at the name, or at a component, is refused
      `index_corrupt`, "a symbolic link, not followed", and an index directory reached through a
      link still opens. SQLite looks at each component before it opens the name, which it opens
      without following a link: a link swapped in at a directory on the way after that look is
      followed, as under Location above. The checked file's descriptor stays with the caller.
    - What still passes on Linux, between the check and SQLite's open: a regular file renamed in
      at the path is read under the checks every connection gets (Shape, below), with the
      checked file's budget, under the ceiling and the heap limit; a FIFO renamed in costs the
      verb the 10 s and fails it `index_corrupt`, its open left waiting on its thread, with no
      descriptor of the process, until a writer opens the FIFO. A process holds at most 1,024
      such opens at once (`PARKED_OPENS`), each a thread with a few pages of its stack and 3 KB
      of SQLite's heap; past them every open of a saved scan is refused at once,
      `index_corrupt`, and a save's, which shares the count, `index_write_failed`, until those
      end or the process restarts. A save's setup left waiting, on a FIFO at its journal's name
      (Location, above), counts among them and holds more: SQLite's whole connection to the
      file, one descriptor of the process and about 59 KiB of SQLite's heap, about 73 KiB
      resident on macOS; at the cap, 1,024 descriptors and 59 MiB of the heap. A call that opens
      every saved scan (the latest of a path, or every scan `duscope_scans` lists) waits 10 s
      for each one swapped so, and the calls behind it wait for it. Nothing bounds the total:
      whoever made a FIFO can end its open by opening the FIFO to write, and each race won after
      that costs a call 10 s again.
    - Past that cap a scan that cannot be opened is passed over wherever duscope looks for one:
      a verb not given `--scan` takes the newest scan of the path that opens, and where none
      does, answers as where no saved scan holds the path (a verb that scans then scans the tree
      itself; under `--no-scan` it answers `scan_not_found`); `duscope scans` and
      `duscope_scans` leave it out, with a line on stderr; and the MCP server's tools answer
      `scan_not_found`, for a scan named by its id too. Only a scan named on the command line,
      by id or by file, answers `index_corrupt`.
  - **Shape.** The writer's tables, each column the writer declares there as it declares it,
    never generated, `id` the `INTEGER PRIMARY KEY` where it keys a table, and an added column
    plain and nullable; no virtual table, generated column, SQLite statistics or attached
    database; pages of 4 KiB or more; statements of 4 KiB and a schema of 256 objects at most.
    What else the check lets through is inert, as measured: views and triggers, which every
    connection disables, so none is read or fires; tables the writer does not make, which no
    verb reads; indexes beyond the writer's, expression and partial ones included; and a
    column's `COLLATE`, which is not compared. Every connection to a saved scan is checked so
    before its first statement, `query --sql`'s sandbox included, and the schema checked is the
    one every later statement of that connection reads: SQLite loads an immutable connection's
    schema once (`harden`; `check_schema`, `shape` and `held_to_layout`; the page size in
    `page_size`; `Index::connect_again`).
  - **Memory.** SQLite's heap is held to 256 MiB in the process (`harden`, `HEAP_LIMIT`). Each
    name is bounded where it is decoded: 1 KiB, the root's path 4 KiB (`name_of`, `error_name`,
    `NAME_BYTES`, `NAME_LENGTH`). What the reader keeps is bounded by the file's bytes or a
    fixed cap: a read that keeps every row by the bytes the file holds (`Kept`), the entries it
    caches by 16 MiB of names for the blocks and 16 MiB for single entries (`Caps`), and a path
    by one name a level, each held in the file (`Ancestry`,
    `crates/duscope-core/src/ancestry.rs`).
  - **Time.** Each statement stops at the step budget drawn from what the file holds, 2^35
    steps at most (`Budget`, `budget_pages`), and the open at its deadline. Within these a
    crafted file can still cost each statement a verb runs about 7 minutes at the ceiling, and each
    seek that meets an index key overflowing into data the file holds a copy of that key, up to
    256 MiB, in a step the budget does not count: the seeks times the copy.

  A crafted scan is read within these bounds, and its cost inside them is a documented limit.
- **Every open, trusted or not.** The rules are in `crates/duscope-core/src/index/reader.rs`.
  - **Mode:** read-only and immutable (`mode=ro&immutable=1`), with `SQLITE_DBCONFIG_DEFENSIVE`
    set and the schema untrusted.
  - **Disabled:** views, triggers and attached databases. A view cannot be read, even one that
    takes the name of a table duscope reads, and a trigger never fires.
  - **Limits:** statements of at most 4 KiB, the schema's included (an index's longest is under
    1 KiB); strings and BLOBs of at most 4 KiB, which the root's row needs for the root's path,
    but the values of `scan_meta` and `scan_volumes` (1 MB); and a name below the root of at
    most 1 KiB, the most a filesystem gives (Linux 255 bytes, macOS 765, FUSE 1,024), refused
    `index_corrupt` where a verb reads it (`explain` aside). A file whose pages are smaller than
    4 KiB, the size every index is written with, is refused. `scan_meta` is read whole as the
    file opens: past 64 rows, or 2 MiB of keys and values, the file is refused.
  - **Memory:** SQLite's heap is held to 256 MiB in the process from the first saved scan
    opened on (`PRAGMA hard_heap_limit`, the figure `query --sql` already set): SQLite reads an
    index key too long for its page whole to compare it, so one key can claim as many bytes as
    the file holds, and a read that needs more than 256 MiB fails `index_corrupt`, saying so.
    The limit is the process's and stays: the save a `rescan` makes after reading the scan it
    starts from, and every save and query of `duscope mcp`, run under it too. A save sorts
    through a temporary file in about 2 MB, far below it; where that file cannot be written and
    the sort is made in memory instead, the indexes of 2.5 million entries took 80 MB, so a save
    of about 8 million entries or more then fails. With pages of 4 KiB a `dirs` row the writer makes
    never overflows its page, so the names a path is built from cost the file their own bytes; a
    crafted one can (the root's, with a path of 4 KiB, or one with a column the file adds). A
    row of `scan_errors` or of an index, whose pages keep about 1,000 bytes of a row, or a
    `files` row with a long `kind` or `ext` can overflow too, and a file can share one overflow
    chain among any number of such rows, at about 500 bytes of file each, so what a read holds
    is bounded by bytes, not by the file's size. A
    verb keeps the entries it reads in blocks of 256 ids, the 32 used last: a block whose names
    take more than 4 MiB is refused (an honest one takes 256 KiB at most), the blocks kept hold
    16 MiB of names at most, and the entries read one at a time 16 MiB more. A pass over a
    subtree's rows reads them 1,024 rows or 4 MiB of names at a time. `scans --check` holds the
    path of the directory it has reached, not one for each directory above it, and checks
    4,096 directories or 1 MiB of paths at a time. A read that keeps every row it reads (the
    volumes, the errors, the directories excluded or on another volume, and `rescan`'s reads of
    the scan it starts from: its directories, volumes, errors and shared members, the entries
    it takes as changed lately, and the directories and files it carries over) holds no more
    bytes than the file holds, counting each row's names and text values (a file's `kind`, a
    volume's mount point, type and options) and 8 bytes for the rest of it: an honest file gives
    such a read each of its rows once, while one whose pages lead back to one another, or whose
    directories overlap, would give it the same rows for as long as the step budget below
    allows. What such a read keeps of a row is more than it counts (a directory of the scan a
    rescan starts from takes 64 bytes beside its name), so a file of short names can make it
    hold several times the file, up to about twenty, before it is refused: linear in the file. A
    directory's subdirectories are read up to the first row that does not follow the one before.
    What a verb returns, its rows and their paths, still grows with what it lists, and a path
    with its depth: each name in it is at most 1 KiB, held in the file once. What it holds to
    choose them does not, but for a few bytes, and no path, for each row that ties with the last
    row kept: `top`, `stale`, `diff` and `caches` (`--by-project` too, with the ten largest
    caches of each project it lists) rank the rows they find by their sort keys alone, keeping
    the `--limit` rows ranked first so far, and those whose key ties with the last of them,
    without their paths. Once every row is counted, they order the rows kept that share a key by
    their places in the scan: two rows' paths are one down to the deepest directory both lie
    below, and a name of each below it decides between them. The rows are taken in the order of
    their places, each holding the ids of the directories above it, four bytes a level, in runs
    it shares with the rows taken before it, so that ordering them reads each directory above
    them once: for a row, those it does not share with the row taken before it. Beside those, a
    row copies the ids of a run it parts from midway where the run holds more ids below the part
    than above it, or holds 32 or fewer with the new ones: together the rows copy no more ids
    than ordering reads and 32 for each row, and a row holds at most twice its depth of ids and
    a run for each level at most (64 bytes beside its ids): ordering holds those of the
    `--limit` rows ranked first so far and of the row taken last. `caches --by-project`
    places a project's caches from the project's directory down. Two scans of different roots,
    and a damaged scan's names (empty, holding a `/`, or one name twice in a directory), leave
    two rows to their paths, spelled whole, as do two projects above the scanned root, whose
    paths are parts of its own. They build no path for a row they rank and pass over, whatever
    order the keys come in, but for a row left to its path that ties with one kept, spelled to
    weigh it; a glob, regex or exclude still builds each row's path to match it, and a later
    page (`--cursor`) those of the rows that tie with its cursor. `diff` and `caches` build the
    paths of the rows they list in the order of the rows' places in the scan, each from the one
    before it, so that a directory on them is read once whatever order the rows rank in. `top`
    and `stale` spell so the paths of a key's rows listed whole, to sort them by those, then
    build each row's path again as they write the row, in the order the rows rank, each from the
    path before it: a row reads the directories its path does not share with that one. With no
    limit (`--all`, `--format ndjson`) every row is listed and its path held. `tree` and the
    viewer sort a directory's entries by their names, which order them as their paths do, and
    build no path to sort them. `clean`'s plan, the viewer's clean and `duscope_delete` keep the
    directories under an item that the scan did not enter by their ids, and find them by name as
    their walk reaches them. Their bound: beyond the pass over the scan's entries that a verb
    makes anyway (reading each entry, at the costs named below for an index without its indexes,
    ranking it by its key, ordering the rows tied with the last kept, and building the paths
    that a glob, regex, exclude or later page matches), the time of `top`, `stale`, `diff`,
    `caches` and `tree` is linear in the rows they list times their depth, with a logarithm's
    factor where they sort them by path, and their memory linear in `--limit` times the depth,
    or in their answer with no limit. Beside that they hold no path: a few bytes for each row
    tied with the last kept (16 in `top` and `stale`, 48 in `diff`) and for each cache `caches`
    finds, and in `tree` 16 bytes for each entry it has yet to visit and the names of the
    directory it sorts. `clean`'s plan takes the time of its walk of the item, of its reads of
    the groups of links and clones among what it would remove (below), and of reading from the
    scan the subdirectories of each directory on the way to one the scan did not enter, and
    holds those directories' ids and, for each directory its walk has open, the names of its
    subdirectories that lead to them; as before, it also builds, one at a time, the absolute
    path of each directory under the item that the scan flags as a mount root or a firmlink, to
    compare it with the mount points of the volumes the scan did not enter. Where the scan's
    excludes left files out (`--exclude`, `--exclude-from`, `--ignore-from`, the configuration's
    `[excludes]`), `clean`'s plan, the viewer's clean and `duscope_delete` also hold, as the walk
    itself does, the name and the parent's id of each directory their walk has listed and not yet
    closed and of each directory above one, and build a file's path below the scan's root only to
    match it, in one buffer that goes from the directory of the file matched before to the next
    one's by the steps between the two. A match reads the whole path, as in the scan's own walk,
    but where every pattern is one extension (`*.log`), which reads it from its end back to its
    last `.`. The plan's figures under an exclude, `*.log`, were measured with debug builds from
    before and after on 2026-12-28, over 2,000 empty directories at the bottom of a chain of
    200-byte names: on arm64 macOS, a plan in a process of its own (the crate's test) raised the
    peak by 2.6 to 2.8 MB at 100 levels, under the pattern or under an `--ignore-from` file's line,
    where it had raised it by 68.4 to 68.7 MB under the pattern (five runs each), and by 5.2 MB at
    1,600 levels (three runs); on Linux x86_64, at 1,600 levels (14.8 MB to free), a dry run of
    `clean` after `scan --exclude '*.log'` peaked at 26.8 to 27.3 MiB and took 0.11 to 0.12 s,
    where it had peaked at 612.2 to 630.0 MiB and taken 0.38 to 0.42 s, against 26.7 to 27.1 MiB
    after a scan with no exclude (three runs each). The figures that follow, for `top`, `diff`,
    `caches`, `summary`, `tree` and the plan of `clean` over directories the scan did not enter,
    were measured on Linux x86_64 (8 vCPUs, kernel 6.8) on 2026-12-26, alone on the machine, with
    release builds of duscope from before these verbs held only the paths they list and from after,
    three runs each, the two alternating, peak resident set and wall time: over saved scans of
    chains of 200-byte names, `top --files --sort path --limit 5` at 2,000 levels, each holding an
    empty file, a scan of 1.2 MB, peaked at 18.8 to 18.9 MiB where it had taken 399.1 to 399.2 MiB,
    `diff --limit 5` of two such scans at 21.3 to 21.5 MiB where 398.9 to 399.3 MiB, and `caches
    --min-size 0 --limit 5` at 1,414 levels, each holding a project and its cache, at 21.5 to
    21.9 MiB where 595.4 to 595.5 MiB; a `summary` of the 2,000-level scan, which builds no
    path, peaks at 11.1 MiB. A dry run of `clean` over a chain with an unreadable directory at
    each of 1,000 levels took 0.03 s and 11.8 to 12.1 MiB where 6.39 to 6.44 s and 203.9 to
    204.4 MiB, and at 2,000 levels 0.04 s and 13.6 to 14.2 MiB where 50.7 to 51.7 s and 781.4 to
    781.6 MiB. Over 1,000 empty files at the bottom of a 1,000-level chain, `tree --depth 1002
    --limit 5` peaked at 11.1 to 11.2 MiB where 205.0 to 205.5 MiB. Over chains of one-byte
    names, `caches --by-project --min-size 0 --limit 5` over 10,000 projects whose caches are of
    one size, side by side at the bottom of a 9,000-level chain, took 0.38 to 0.40 s and peaked
    at 16.6 to 16.7 MiB where 0.57 to 0.58 s and 362.2 to 362.3 MiB, and `top --files --sort
    path --limit 5` over 1,000 empty files there 0.03 s and 12.2 to 12.5 MiB where 8.12 to 8.28
    s and 42.9 to 44.4 MiB. A ranking whose keys improve with each row found builds no path for
    the rows it passes over: `top --files --sort mtime --limit 5` over 32,000 empty files at the
    bottom of a 1,000-level chain, each newer than the one before, took 0.05 s where 0.05 s,
    newest first and oldest first (`-r`). Some rows take longer than they did, within the bound
    (ratios of the medians, after over before): ordering many rows of one key a few levels down,
    up to a few microseconds a row, 1.25 to 1.31 for `caches --by-project` over 20,000 or 50,000
    projects of one size 100 or five levels down, 1.20 for `caches` with no limit over the
    50,000, 1.14 for `diff --limit 5` over 100,000 files of one size five levels down (0.32 to
    0.33 s where 0.28 s) and 1.09 with no limit (0.48 to 0.49 s where 0.44 s), and 1.25 for
    `diff` at its default limit over 2,000,000 changes of one size, a million empty files in
    1,000 directories each renamed (3.79 to 3.81 s where 3.03 to 3.08 s, peaking at 112.7 to
    113.2 MiB where 240.0 to 240.3 MiB); about 1 µs for each directory a tied row does not share
    with the row before it, 1.18 to 1.33 for `diff --limit 5` and `top --files --sort path -r
    --limit 100` over 1,000 tied files, each 100 levels down a branch of its own; the paths
    `caches --by-project` lists, which it reads from the scan where its pass held them, 1.05 to
    1.07 with no limit over a project at every level of a 9,000-level chain, and 1.67 to 3.00
    over 1,000 projects each at the bottom of a 100-level branch of its own or 100 of 1,000
    levels (0.10 to 0.17 s where 0.04 to 0.07 s); a project's caches of one size ordered from
    the project down, 1.02 with no limit over 1,000 projects of twelve such caches below 9,000
    levels, ten of each listed; and `caches --loose --by-project --limit 5` over 1,000 caches of
    one size below 9,000 levels, 1.06 to 1.08 by either size and with no limit (medians of 21
    runs each, 182.1 to 183.3 ms where 168.6 to 172.3 ms; every run between 176.1 and 192.1 ms
    where between 164.4 and 179.8 ms). Over the branches of their own, `caches --by-project`
    peaked up to 1.5 MiB above its peak before, every other command within 0.6 MiB of its peak
    before or below it. `explain --extents` (`--clones` is its former name) holds one path at a
    time, a directory's and one name of at most 1 KiB, whatever the directory holds. An
    incremental `rescan` (macOS) holds the directories of the scan it
    starts from that it reads again for an entry changed lately, or where the scan entered
    another volume, and those on the way down to them, by their ids: four bytes each, whatever
    their depth. It replays a volume's history at 64 of the directories where the scan entered
    it at most, and at 256 of all volumes (`crates/duscope-core/src/rescan/incremental.rs`,
    `VOLUME_ENTRY_POINTS`, `ENTRY_POINTS`), building each one's path, the depth times a name,
    for its replay alone; they are counted before any path is built, and past them a volume
    below the root is read whole and the root's falls back to a full rescan (`history_gone`).
  - **Steps:** every statement run on the file stops after 65,536 virtual-machine steps for each
    page the file holds, 1,048,576 at least and 2^35 (about 34 billion) at most, failing
    `index_corrupt`: many times what reading every row of an honest file takes, so no honest file
    meets it, while a file whose pages lead back to one another, which a statement would follow
    for ever, fails at its first such statement. The budget bounds one statement, not a read of
    many: a read of a range of rows a page at a time runs a statement for each page, and ends
    because each page's rows are held to the ids it asked for, in id order, so that the next page
    starts past it; a file whose pages lead back to earlier ones gives a page rows out of that
    range or order, and the read fails `index_corrupt` at the first such row its statement returns,
    or ends without them where the statement leaves those rows out. `by-type`'s seeks through the
    files of one size end the same way: each row must lie past every row read before it. The
    pages a file holds are its page count, but where its blocks on disk (`st_blocks`) hold
    fewer than an eighth of them, the data it holds are asked (`lseek`'s `SEEK_DATA` and
    `SEEK_HOLE`): a file whose data fill fewer than half the pages it claims is
    refused as it opens, `index_corrupt`, and one whose data fill more is read with the larger of 8
    for each page its blocks hold and the pages its data fill. A file whose blocks hold an eighth of
    its claim or more is not asked, and is read with its claim, up to 8 times the pages its blocks
    hold: its time grows with that, not with the data it holds. A page count follows the file's
    length and header, which a sparse file claims without holding, and its holes hold no data. An
    honest file is data from end to end, so a filesystem that compresses it (2 to 3.6 times,
    measured; APFS's own compression 2.3 times on T2's index and 3.5 times on T3's) or has not yet
    counted its blocks (OpenZFS, until a write's transaction group syncs, seconds after a save)
    still leaves it its budget. Where the filesystem does not say where the data lie, a file keeps
    its claim, and a crafted one is held by the ceiling and the heap limit alone: an NFSv3 client
    reports a whole file as data; OpenZFS reports a file whose writes have not synced as data from
    end to end, which a planted sparse file rewritten every fraction of a second always is; and on
    an OpenZFS dataset that compresses, a file of repeated pages holds all it claims as data in a
    few blocks. APFS reports no data for a file it compresses itself, which is read with 8 pages for
    each page its blocks hold. Once one read of a file has met the budget, every later read of it
    fails at once.
  - **Refused schemas:** a schema with a virtual table, or with more than 256 objects, is refused.
    What each object is comes from SQLite's own reading of the schema, never from its text, and no
    virtual table is connected to find out (`PRAGMA table_xinfo` prepared with
    `SQLITE_PREPARE_NO_VTAB`), so no module is connected to the file or reads its rows in any
    build: this repository's builds compile in no module, and a build with SQLite's default
    modules, as `cargo install duscope` makes, refuses the file the same way, its modules asked
    only, as the schema loads, whether a table's name is one of their own. The schema's cost is
    bounded while it loads, before its objects are counted: each statement stops at 4 KiB, and the
    load stops a little past 256 objects' rows, whether or not they parse. Each row of the schema
    must then be as SQLite writes it: its type byte for byte `table`, `index`, `view` or `trigger`,
    and its names without a NUL. SQLite holds a row to its statement only as far as a NUL, so a
    table typed `table` and a NUL more would otherwise be a table to SQLite and escape the shape
    below. Where the schema has no view, SQLite's own list of its tables (`PRAGMA table_list`) must
    name the same tables. A file carrying SQLite's statistics (a table whose name starts
    `sqlite_stat`, as `sqlite_stat1` and `sqlite_stat4` do), which only `ANALYZE` writes and
    duscope never runs, is refused: they would move SQLite's planner off an index, so that a read
    meant to search one directory's rows read the rest of the table.
  - **Shape:** each table duscope reads (`scan_meta`, `scan_volumes`, `dirs`, `files`,
    `hardlinks`, `clones`, `shared_members`, `scan_errors`, `type_stats`) must have the columns
    the writer gives it, each declared as the writer declares it and none generated, with `id`
    the `INTEGER PRIMARY KEY` of each table it keys, before any row of the file is read. A column
    the file adds must be plain and nullable, as a later minor version adds one. A file that
    departs from that is refused: a generated column would run an expression of the file's on
    every row read, and a table without its key would be read whole for each lookup.
  - **Secondary indexes:** the format promises none, so duscope names one only where SQLite
    plans a search through it: `files_allocated` for the largest files, and `dirs_parent_name`
    for a directory's subdirectories and a name in a directory, which must be read by a search
    on `parent_id` in SQLite's own plan of the statement that names it. Without
    `dirs_parent_name`, a directory's subdirectories are read from sibling to sibling, so that a
    walk down the tree reads each directory's row a bounded number of times however deep the
    tree. Through the index, each must lie in the directory's ids after its own files and after
    the subtree of the one before, or they are read again from sibling to sibling, so an index
    that lists a directory in two parents is not followed twice. Two costs are still not linear
    in the rows a verb reads: without `dirs_parent_name`, a name is found in a directory by
    reading its subdirectories, so `export` reads one directory's subdirectories once for each
    volume `scan_volumes` lists in it that the scan did not enter; and without
    `files_allocated`, the walk that finds the files tied at a size reads the files of each
    subtree it enters, which a deep chain over many files makes its depth times its files.
    `clean`, with the viewer's clean and the MCP server's delete, reads `hardlinks` and
    `shared_members` whole at most once each, however many groups of links or clones lie among
    the entries it would remove.
  - **Versions:** the major `index_version` must be this build's, and `tool_version` must name
    a duscope version.
  - **Errors:** a refused file is `index_corrupt` or `index_version_mismatch`, exit 5.
  - **Dates:** a saved scan whose `started_at` or `finished_at` lies more than an hour after now
    is never the latest scan of a path, for a verb or an MCP tool, and `scans --prune` removes
    it: its date would otherwise keep it the newest scan of its root, and too young to prune, for
    as long as the date lay ahead. Named by `--scan`, it still opens.
  - **Rows:** a row whose ids break the index's layout never makes a verb read for ever, nor do
    rows a page of a read gives out of order: a read of a range of ids a page at a time fails
    `index_corrupt` at a row before or past the ids its page asked for, or not after the row
    before it, so each page starts past the one before; and a walk down the tree reads each
    entry once however the rows lie. A verb that reads such a row
    fails `index_corrupt`, exit 5, and so does one that meets an id no row holds, at the first;
    a verb that does not may answer from the rows it read, with no warning. What a verb reads,
    and so holds, is this:
    - Asked about a directory below the root (`top --files DIR`, `by-type DIR`, `summary DIR`,
      `explain DIR`, `clean DIR` and the rest), a verb that reads the directory's ids as one
      range holds every row of `dirs` in them first: each nests under it, its parent among those
      ids and its own ids inside its parent's, after its parent's files, and the
      subdirectories' subtrees fill each directory's ids after its files. A verb that walks the
      directory instead (`tree DIR`, and `diff`, which walks both scans from the root or from
      `--under DIR`) holds each directory's children as it lists them. A
      directory whose `last_id` takes in its later siblings fails either way, so their files are
      never counted, listed or priced as its own. A sum over the directory then takes in each
      row of `files` whose id lies in its ids, which the layout makes the directory's. A
      directory the scan listed without entering (excluded, a cache, an automount) holds no
      rows; one that does fails in the same range read (`diff` reads no range, and lists such
      rows as stored), and `clean` prices a directory with rows under one it does not compare
      from its walk of the tree, `upper_bound`.
    - Asked about the root, a verb that reads every row as one range (`by-type`, `caches`,
      `export`) holds each row it reads to where the rows before it place it: its parent the
      innermost directory whose ids take it in, a file within that directory's files, a
      directory with its ids inside its parent's. `export DIR` holds the directory's rows
      first, as the verbs above do, and writes nothing of a file that fails.
    - A range read that sums or lists the rows of a range of ids is held to each id of the
      range. `export`, `clean`'s tally of each directory it compares with the tree, and the
      directories `rescan --incremental` keeps from the saved scan and grafts into the new one
      read `dirs` and `files` together in id order, and hold that each id is the next and the
      last is the range's: a page that SQLite reads as the end of the rows fails the read at
      the first id it did not reach, where the verb answered from the rows before it.
      `by-type` and the `total_count` of `top --files` with a filter and of `stale` (and of
      the MCP server's `duscope_by_type`, `duscope_top` and `duscope_stale`), which only add
      the rows up, hold four figures that the statement reading them takes of their ids:
      the count of rows, the least id, the greatest and their sum, with the directories' in
      the range, must be those of each id of the range once. Ids are each table's integer
      primary key, so a file whose pages are whole gives no id twice, and a read cut short,
      one whose damaged key reads below the range, and one that reads a page twice in place of
      another all fail. A crafted file whose keys repeat in pairs that balance, one above and
      one below each id they take the place of, passes the four figures: these verbs then
      add up the wrong rows and answer, but every row such a read adds lies inside the range
      and it adds no more rows than the range has ids. (`by-type` of the root also counts the
      executable files without an extension in a read of the whole of `files`, which neither
      hold covers.) The count of `top --files` and `stale` is held where it is read from the
      directory's range of ids: a size filter over a large directory counted along the index
      of sizes, and a depth filter counted directory by directory, are held by neither. The
      rows of `shared_members` and
      `hardlinks` are not one for each id: `export` holds each file of more than one link, or
      of a count the scan did not know, to its group there (not a file in a directory on an
      overlay, whose links the scan leaves out of the groups on purpose), and `clean` counts
      each item's rows again in its whole read of `shared_members` and fails where the two
      counts differ.
      `by-type` of the root reads `type_stats` whole in one pass that keeps no row it has
      added, each key held above the one before, so pages that lead back to a row it gave
      fail at that row.
    - Each entry it lists by path, and each directory that path climbs through: each lies where
      its parent's ids place it, and its name is at most 1 KiB and would name no other entry
      joined to a path (not empty, `.` or `..`, without a `/`), so a path names the entry its
      row describes; a name holding a NUL is read as stored, and makes a path no system call
      takes whole. A row of `files` is never a directory. Each step is held to its parent's ids
      alone: a directory that names as its parent one further up, whose ids take it in too,
      breaks the layout only against the rows between, which such a verb need not read; a range
      read of a directory above it (the first point), `tree` and `scans --check` refuse it.
    - The root: `scan_meta.root` is absolute, without a NUL or a `..` component, or the file is
      refused when it opens; a `.` component, which v0.4.0 kept in an imported root, is read as
      the directory it names. So is an `n_entries` past the highest id + 1 refused.
    - `explain --errors`: each row of `scan_errors` names a directory of `dirs`, and an entry's
      name as the first point holds one.

    The figures a verb shows (a directory's `cum_*` totals and counts, `type_stats`) are read as
    stored, and `query --sql` reads rows as they are: none of this checks them. `scans --check`
    reads every row: the ids run from 0 with none left out, each entry lies where its parent's
    ids place it, every name below the root is a name (without a NUL too), each directory's
    totals, counts, newest time and depth are what the rows of its subtree make, `type_stats`
    is what the files make, each file's kind (`file`, `symlink` or `other`) and extension are
    ones a scan writes, no size is negative, each hard-link and clone group's `first_id` is its
    lowest member, each file charged none of its bytes is a later member of a group whose first
    member comes before it, and each row of `scan_errors` names a directory and a name without
    a NUL. `clean` holds the totals of each directory it prices from the scan to that
    directory's rows, which it has just compared with the tree, and those rows to the same
    rules; it still trusts which group the scan puts a file in, and its dataless flags, so rows
    that match the tree but put a file in a group it is not in, after the group's first member,
    price the directory lower. A directory the excludes kept the scan out of counts nothing in the totals
    above it, which every file duscope opens records (`index_version` 2.2 and later): both checks
    hold its rows to that from the first. A 2.0 or 2.1 file, which may count the directory's own
    size there, is of another major and refused before its rows are read.
- **Indexes are snapshots.** Each index is written to a temporary file and renamed into place.
  Nothing edits an index after that.
- **Permissions.** The index directory and its `scans`, `out` and `mcp` directories are 0700.
  Each index file, each spill file in `out`, each mark in `mcp` and the handle key are 0600.
  duscope gives each its mode as it makes it, whatever the umask, and makes each directory on
  the way to the index directory 0700 too. duscope still reads a looser directory, a looser
  index file, or one another user owns, but it prints a warning on stderr with the `chmod` that
  fixes it.
- **A scan not kept.** A verb that scans a tree without saving the scan (`--no-save`, or no index
  directory) writes its index to a directory of its own in the temporary directory,
  `duscope-<verb>-` and 16 hex digits read from `/dev/urandom`, made 0700 where nothing was.
  Another user of a shared temporary directory cannot know the name ahead of the verb, so cannot
  make it first; where a name is taken all the same, duscope draws another, four times at most,
  and then fails with `io_error`. It removes the directory when the verb ends, whether it
  succeeds or fails, and so on Ctrl-C, which duscope handles, and on `SIGTERM` or `SIGHUP` while
  the index is written, which stop the write and then end the process by that signal. A run
  ended any other way (killed by `SIGKILL`, by another signal or by those two outside the write,
  or a crash) leaves the directory and the index in it, still 0700, until something else
  removes them.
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
  - **If it fails.** Where the temporary directory is full, no directory will take the file, or
    the directory's path is too long for SQLite to name a file in it (about 490 bytes; on Linux
    only where the filesystem cannot open an unnamed file), duscope builds the index file again
    with the sort in memory, and warns on stderr; in a process that has read a saved scan first,
    under the 256 MiB heap limit above. The sort in memory is what sets the bounds of an import
    ([Limits on memory and time](#limits-on-memory-and-time)): 23 times the size of a file not
    gzipped and 18 MiB, and 4.5 GiB for a gzipped one.

#### 4. The scanned tree

A tree is anyone's: its names, links and sizes are input, as are the files of other tools that
`import` reads.

- **Names are bytes.** The index stores them as BLOBs. JSON carries invalid UTF-8 as a lossy `name`
  and the bytes in base64 (`name_raw`). Output for people (every line of the table format, the line
  under a table, `clean`'s plan and its line for each item that failed; the files `agent --skill`
  lists; the treemap, in the terminal and in the picture `render` draws, its title included; the
  text block of an MCP tool's result, on one line; and messages and logs on stderr) shows as escapes
  (`\x1b`, `\x202e`) the characters that would drive a terminal or change how the text around them
  reads: control characters (C0, DEL and C1), the bidirectional formatting characters (U+061C,
  U+200E, U+200F, U+202A to U+202E, U+2066 to U+2069), the zero-width spaces and joiners (U+200B to
  U+200D, U+2060, U+FEFF), and the line and paragraph separators (U+2028, U+2029); and it shows a
  backslash as `\\`, so that a name cannot pass for an escape. `--plain` writes every field by the
  same rule, a byte that is not UTF-8 as U+FFFD, whatever chose the format (the flag, `-o`, `CI`,
  `DUSCOPE_FORMAT` or the configuration) and wherever it goes, so a record holds no tab or newline
  but its own and nothing in it drives a terminal. SVG output escapes names as XML. JSON and the
  formats of `export` carry names as data, not for people, and `export` never writes its formats to
  a terminal: a program that shows a name it read from them should escape it as it shows it. All
  the JSON duscope writes (an envelope and its `ndjson` lines, `export`'s ncdu and `ndjson` files,
  the MCP server's messages) writes control characters as escapes (`\n`, `\u001b`), DEL and C1
  (U+007F to U+009F) among them (`\u009b`), which a JSON reader reads as the same characters; each
  limit on how long JSON is counts an escape as the characters it is written in. Names reach an
  agent as they are, in JSON and in an MCP tool's structured content: a client should read them as
  data, whatever they say.
- **Links.** The scanner never follows symbolic links unless `--follow-symlinks` is given. It
  does not cross onto another filesystem with `-x`, and it does not enter network filesystems
  without `--include-network`. On Linux it does not enter an automount point the kernel has not
  mounted, which reading would mount: under `-x` never, and otherwise only with
  `--include-network`, as a network filesystem.
- **The directories it lists.** Every walk (a scan, a `rescan`, `clean`'s plan, a tool call's
  scan) reads a directory only when it is the one its parent listed. It opens the directory by
  its name relative to the parent's descriptor; past the descriptors it keeps open (1,024, or
  half the soft descriptor limit when that is less), by the names below the nearest directory
  it holds open, the root at least, in pieces shorter than `PATH_MAX`, and a stat batch opens
  it again the same way. After each open it compares the directory's device and inode with
  what the listing read (on macOS read as a listing reads them, with each volume's own device).
  A directory that differs, swapped for another, moved, or mounted on since its parent was
  listed, is not read and is reported vanished (`vanished`); the walk goes on.
  - **No link on the way.** No symbolic link is followed in any component of such an open: the
    open refuses a link at the directory's name or on the way to it, and the directory is
    reported vanished (`vanished`), as the tree changed since the listing; that is no error,
    and `--strict` does not fail for it. macOS opens with `O_NOFOLLOW_ANY`, honoured since
    macOS 11, the oldest macOS duscope runs on; Linux with `openat2` and `RESOLVE_NO_SYMLINKS`
    (Linux 5.6, older than the oldest Linux duscope supports, 5.10). Where neither is to be had
    (a seccomp filter that refuses `openat2`, a build from crates.io run on a macOS older than
    11, which ignores the flag and is said so once on stderr), the walk opens each name on its
    own with `O_NOFOLLOW`, which refuses a link as well.
  - **A mount after the listing.** A directory something is mounted on after its parent was
    listed is not read: the walk decided whether to enter it (`-x`, network and kernel
    filesystems) on the directory listed, and the mount's root is another directory, so it is
    reported vanished, `-x` or not. The exceptions are where opening a directory can mount a
    filesystem on it, and only where the walk enters a filesystem of that kind: on Linux an
    automount point (`--include-network` without `-x`), a name in any directory on an autofs mount,
    which mounts what the map gives there (the same), and a snapshot in a ZFS dataset's
    `.zfs/snapshot` (without `-x`); on macOS the root of an autofs mount and a name in any
    directory on it, which mount what the map gives (`--include-network` without `-x`). Such an
    open is read when it gives the root of a mount on another device (on macOS, a volume's root by
    its mount status); on Linux before 5.8, which marks no mount's root, when it gives another
    device at the point's one name opened with no link followed, where nothing but what was mounted
    there can be. On a filesystem whose inode numbers are not stable (see "Not promised" below), a
    directory is also asked which mount it is on, where the kernel says (Linux 5.8 and later);
    before 5.8 and on macOS, where it does not, a mount of another directory of the same volume
    made at a listed name during the scan, by someone with the right to mount, is read. On Linux
    5.8 to 6.7 the mount id is the mount table's, which the next mount is given as soon as it is
    freed: there, where someone with the right to mount unmounts a listed mount during the scan and
    mounts another directory of the same volume in its place, and the new mount takes the freed id,
    its root is read as the one listed, on any filesystem. From Linux 6.8 the id is never given to
    another mount.
  - **The root is held.** A scan from a shell resolves its root once, as before, then opens it
    from `/` one name at a time with no link followed and reads what it holds: its entry, its
    volume and its tree. A root, or a directory on the way to it, swapped for a symbolic link
    after it was resolved fails the scan with `path_changed`, and nothing is read or saved. A
    root of `/` is opened by its path: no link can stand in for it. On macOS 11 and 12, which
    open each directory on the way to read it, a `scan` or `rescan` whose root lies below a
    directory that may be searched but not read fails (`permission_denied`)
    ([docs/limits.md](docs/limits.md#a-folder-that-may-be-searched-but-not-read-on-macos-11-and-12)).
  - **Names.** A name a listing gives that is not one path component (empty, `.` or `..` where
    a filesystem's bulk read reports them, or holding `/` or NUL) is never an entry, from any
    filesystem or provider: it is not opened, read or saved. The walk warns of it on stderr,
    naming the directory, and counts it as an entry that could not be read (`partial_read`).
  - **Not promised.** The comparison is of the device and inode numbers the filesystem reports.
    A directory removed and another made at its name between the listing and the open, given
    the same inode number, is read as the one listed. On filesystems whose inode numbers aren't
    stable (FAT, exFAT, FUSE, overlays without xino, …), a directory moved in between its listing
    and its open from elsewhere on the same filesystem as the mount shows it, for an overlay from
    any of its layers' filesystems, is read; nothing is read through a link, from another
    filesystem, or, where the kernel gives a mount id, from another mount, but on Linux 5.8 to
    6.7 a mount of the same volume that took a listed mount's freed id (above)
    ([docs/limits.md](docs/limits.md#filesystems-whose-inode-numbers-are-not-stable)). An
    overlay knows a directory that a lower layer also holds by the lower directory's number, so
    its upper part, changed beneath the mount, is read as the one listed, `xino` or not; writing
    into a mounted overlay's layers is outside what the kernel defines. A listed mount's root
    that opens with another number on the same device (a FUSE filesystem numbers its root again
    when the open asks it) is read, on any filesystem, when it is the root of the mount listed,
    by the mount's id. From Linux 6.8 that id is never given to another mount; Linux 5.8 to 6.7
    gives it to the next mount once it is freed, so there a mount of the same volume made in the
    listed one's place and given its id is read.
    Under `--follow-symlinks` a link to a directory is resolved by its path when it is met, and
    the directory it led to is read only when it is the one resolved; `--exclude-caches` looks
    for `CACHEDIR.TAG` by path, which decides only whether a directory is left out.
- **No reads of contents.** The scanner reads file metadata only, never file contents. There are
  two exceptions:
  - the 43-byte `CACHEDIR.TAG` check;
  - `explain`'s FIEMAP ioctl.

  Besides these, it reads the two system tables that describe the layout: macOS's
  `/usr/share/firmlinks` and Linux's `/proc/self/mountinfo`. It writes nothing.

  On macOS an incremental `rescan` also asks libproc which files the scanning user's own
  processes hold open for writing below the root: each such process's descriptors, and each
  vnode descriptor's open flags, volume, inode and path; it then asks the volume for each such
  file's path by its inode (`fsgetpath`). It opens none of the files. Run by an ordinary user
  it needs no privilege and reads no other user's processes; run as root, it reads every
  process's descriptors, as root may, so that a file any user's process holds open for
  writing is read again.

  When macOS's privacy protections refuse a scan the folders they guard, the
  `full_disk_access_missing` warning names the app the grant belongs to. To find it, duscope
  asks libproc for its parent process's executable path (`proc_pidpath`), then for each
  ancestor's in turn (its parent's id by `PROC_PIDT_SHORTBSDINFO`, at most 64 levels up), until
  one runs from an app bundle. These questions go to another user's process too where one is on
  the way (`login`, between a terminal and its shell, is root's), and need no privilege. Of the
  answers, a parent's id and an executable's path, only the app's name is kept, in the warning.

  `explain`, and so the `duscope_explain` tool, is not the scanner: for its git facts it reads
  what git reads (`.git` and what it names, `.gitignore`, `info/exclude`, the configuration and
  the file its `core.excludesFile` names, and the repository's index). It parses them and runs
  nothing. It reads each one only when it is a regular file, and never past a cap: 64 KiB for
  `.git` and `commondir`, 1 MiB per configuration file, 1 MiB for all the ignore files of one
  lookup together (in a tool call, 1 MiB for those within the server's roots and 1 MiB for those
  outside, so that what lies outside never decides whether a file within still fits), 1 GiB for
  the index. So a FIFO or a device in a repository cannot stall `explain` or make it read
  without end. What a repository's files make it hold is bounded: the ignore patterns, parsed,
  take at most about 45 MB, twice that in a tool call, and the index is held as read, 1 GiB at
  most, or 2 GiB for a split index and the shared index it names. So is the time they take: a
  pattern holds at most 8 `**` and its line at most 4,096 bytes, or the lookup fails (the limits
  table above), and a stopped call matches no more patterns. A `.gitignore` that is a
  symbolic link is not followed, as git has not followed one since 2.32.

  In a tool call each of git's files is read through descriptors. A file of the repository is
  read with no link followed in any component, its own name included: a link reads as absent,
  and a `.git` or an index that is one fails the lookup. A path a file names (a `.git` file's
  `gitdir:`, a worktree's `commondir`, `core.excludesFile`), and the user's own configuration
  and excludes file, are first followed one name at a time, links included, under the rule
  that follows, and the file found is read the same way. What a repository's files within
  the server's roots name, which a client that can write there may have set, is read only where
  every name on the way lies within the roots or is a directory above one, and the file itself
  within them, and is otherwise absent, whatever is there; within a root is within its
  directory, known by device and inode, however the path spells it. A `.git` or `commondir`
  outside the roots, which a client that writes only within them cannot have set, is followed
  as written, so a server rooted inside a submodule or a linked worktree still has git facts;
  a repository's
  `core.excludesFile` is read only within the roots, wherever its configuration lies. The
  user's own configuration (`~/.gitconfig`, `$XDG_CONFIG_HOME/git/config`) and the excludes
  file it names are read wherever they lie, but one within the roots leads only within them. A
  failed lookup names a `.git` or a `.gitignore` within the roots by its path and any other file
  by its role, and every failure of a git directory a client may have named has one text, so no
  git fact or failure holds text read from a file, nor a path built from it. The cost: a server
  rooted at a submodule or a linked worktree whose git directory lies elsewhere has no git
  facts; a repository's own `core.excludesFile` outside the roots is ignored; a link in a git
  directory reads as absent, but for an index that is one, which fails the lookup; and a user's
  configuration within the roots that links out of them, as a dotfile manager's may, is not
  read, so the default ignore file (`$XDG_CONFIG_HOME/git/ignore`) is used where git would use
  the one that configuration names. What is left: through a `.git` above the roots, git's files
  outside them are read as git reads them, and so is the user's own ignore file wherever it
  lies. A client that names a path under the roots learns whether it matches a whole line of
  such an ignore file, or an index there tracks it, or that the file cannot be read or holds a
  pattern past the caps on gitignore patterns (the same text for every line and every cap), and
  never the file's text; a call tests as many names as its path holds, so a line among N
  candidates takes about log2 N calls. A failed lookup also tells whether the user's own git
  configuration parses, which of `core.ignoreCase`, `core.precomposeUnicode` and
  `core.excludesFile` holds a value git refuses (or another user's home), and whether the
  excludes file is a directory: by the file's role, with no line and no value. These rules hold
  for a client that writes nothing outside the
  server's roots. One whose writes reach further writes files duscope reads as outside: through
  a link the user made in a root to a directory outside, the user's own configuration or ignore
  file kept there, which then lead where it says; above the roots, a `.git` naming any
  directory, so that a reply tells whether that directory is a git directory, and a
  `.gitignore` that fills the 1 MiB of what lies outside, so that a reply tells the size of the
  user's own ignore file.
  No read opens a directory whose path is longer than 4,096 bytes: a file one of them names in
  such a directory is not read, and the git lookup fails. And
  `explain` and `caches` look for the markers that make a directory a cache in every directory
  above the path up to `/`. In a tool call a directory outside the roots is asked only for the
  vendored rules' markers (`package.json`, `Cargo.toml`, `pyproject.toml`, `setup.py`,
  `requirements.txt`, `build.gradle`, `build.gradle.kts`, `CMakeLists.txt`, `Podfile` and
  `composer.json`), so a reply can say whether one of those names is present in a directory
  above the roots, and which; nothing else of it comes back. Any other name, a marker of a
  `[caches] extra` table, is looked for only within the roots, whoever's configuration names the
  table: a client that writes within them may have written it, and would choose the names.
- **Imports.** `import` reads ncdu's and gdu's JSON and GrandPerspective's XML with in-tree
  streaming parsers.
  - Gzip is decompressed through a 1 GiB cap, and a gzipped file's tree held to 8,388,608
    entries and 4,096 levels below its root, in proportion to it (the limits table above). An
    input that is not a regular file, a pipe above all, has no size to bound its tree, and is
    read through the same cap and held to the same limits, gzipped or not; a regular file not
    gzipped is held by its size alone. A refusal past one of them hints at such a file and names
    the person to choose it (`fixable_by` `user`), not an agent.
  - A string of ncdu's or gdu's JSON is kept to 4 KiB as it is read, its escapes decoded a
    character at a time, whatever they are; past that it is counted, not kept.
  - A `.gpscan`'s XML is read an event at a time, each event of at most 2 MiB, an element's
    name of at most 256 bytes, refused as its tag is read, and an element passed over nests at
    most 4,096 deep, so that the names the reader keeps of those elements take 1 MiB at most;
    the scan dump and its `ScanInfo` come once each.
  - Names must be names: no `/` or NUL, not `.` or `..`, at most 1 KiB, and unique in their
    directory. The root's path takes at most 4 KiB, as the file gives it and as it is saved,
    absolute (a relative one joined to the working directory). These are the bounds the reader
    of a saved scan holds its names and its root's row to (`NAME_BYTES`, `NAME_LENGTH`, above),
    so no import saves a scan the verbs then refuse: a file past one is refused with `usage`,
    naming the length and the bound, before anything is saved. In a `.gpscan` a name or root
    whose tag takes more than 2 MiB in the file is refused as that tag, naming the 2 MiB a tag
    may take, not its own length.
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
characters shown as escapes. A message is read as plain JSON: every key of every object is a key,
none with a meaning of its own to the JSON library the server is built with, so the server checks
and acts on the arguments the client sent, as the person or the program that approves a call
reads them. Of a name an object holds twice, the server keeps the last, as most JSON readers do.
JSON leaves that to the reader, so a program that approves calls through a reader that keeps the
first can read such a call otherwise.

- **Tools.** A tool is its verb's command line, built from arguments checked against its input
  schema and through the roots: an argument the schema does not name is refused, and a value
  is joined to its flag with `=`, so it is never read as a flag.
- **Refusals.** A path outside the roots, or a handle's item there, is refused with
  `refused_path`, naming the path as the client sent it, or as the handle names it, and saying
  only that it is outside the roots: not what it resolves to, not how the volume spells it, not
  where a link on it leads, and not whether anything is there. A path may lead into a root and
  still be refused for what it passes ("Paths", above). Every path outside the roots gets that
  same refusal, except one holding `..`, a relative one with no scan root and one past 4,096
  bytes: each gets the refusal of that, decided by the path's text alone. Where a refused path
  led goes to the log at debug level alone: `--log-level debug`, or `DUSCOPE_LOG` or
  `RUST_LOG` set to it, as a shell may set them for other programs, and an MCP client may keep
  a server's stderr. `scan_not_found` for a path a scan does not hold, and
  `incompatible_scans`, name the root of a saved scan taken above the roots, as a result's
  `scan` block does. `docs/limits.md` says what a client can still tell apart.
- **What a reply quotes.** No tool's error holds text read from a file, nor a path built from
  such text, but for the root of a saved scan that `scan_not_found` and `incompatible_scans`
  name (above). A failed git lookup in `duscope_explain` names a `.git` or a `.gitignore` within
  the roots by its path and any other of git's files by its role. A verb that cannot use
  duscope's configuration, or the file its `[caches] extra` or `[classes] extra` names, says
  which of them it is and nothing more; the whole failure goes to the log at debug level alone,
  as where a refused path led does, and from a shell the error says it all. The configuration
  may lie within the roots, where it is the client's: in a tool call it is found as the user's
  git configuration is, so one there that leads out of the roots, or is not a regular file, is
  no configuration, as a missing one is; a `--config` that leads out of them fails the call as
  a missing one does (`usage`), and one that is not a regular file fails it (`io_error`). A file
  such a configuration names that leads out of the roots fails every call alike (`usage`),
  whatever lies there. What a failure still tells by its code is of a file within the roots,
  which the client may have written, or of the user's own configuration outside them and what
  it names outside them, which no client chooses.
- **Writes.** `duscope_scan` saves an index, a new file each call unless `max_age` finds a recent
  one, and marks it the server's with an empty file named for its id in the index directory's
  `mcp`. A result past `--max-chars` less 1,000 goes to the index directory's `out`, in a file
  named `<scan>-mcp-<verb>-<time>.json`, and `duscope_explain` makes `handle.key` where there is
  none. As it starts and after each call, the server keeps the newest 16 of those files, within
  64 MiB together (the newest whatever its size), and the newest 8 marked scans, and removes the
  others, each scan with its mark, through the folder opened once without following a link and
  only while the name is the file it listed; a failure is logged and fails no call. It tells its
  own by the name and the mark alone: a scan saved and a spill made from a shell are a person's,
  and `scans --prune`, which no tool runs, removes those past keeping. Servers sharing one index
  directory share the bounds, and a client that can write the index directory can mark a scan
  for removal, as it could remove it.
  With `--allow-delete`, `duscope_delete` moves entries under the roots to the Trash, on macOS and
  Linux alike without following a link on the way to one ([Agent paths and
  handles](#2-agent-paths-and-handles)), and never deletes one permanently. A root itself is
  refused, each item needs its path, a handle that verifies and names that path byte for byte,
  and the bytes it should free, and a call is a dry run unless it says otherwise. No tool writes
  anywhere else.
- **Limits.** A message is at most 1 MiB; a longer line is refused and skipped, unread: a
  `duscope_delete` request whose paths JSON escapes heavily can pass it, and is refused whole,
  before anything is planned. Calls run one
  at a time, in the order they came. At most 64 requests, holding 32 MiB between them once parsed,
  ids included, wait behind the running call: a request past either is answered at once with the
  JSON-RPC error `-31000` and never runs, and the server keeps reading, so a client can still
  cancel. A path is at most 4096 bytes, as named and once resolved. `duscope_scan` has 10
  minutes and the other tools 30 seconds before the call is answered `deadline_exceeded`,
  counted from before its arguments are checked;
  `duscope_query`'s statement keeps the sandbox's 5 seconds. A cancelled or expired scan stops
  within one directory per walk worker, and matches none of that directory's entries left against
  its `[excludes]`. The verbs that read saved scans have no point at which to stop: one runs
  to its end, and the next call waits for it; but once its call is stopped it matches none of its
  globs, or its configuration's, against another path, past the match in progress.

### No network

The binary opens no network socket. There is no telemetry and no update check, and `cargo deny`
bans from the dependency tree the HTTP clients and servers, libcurl, the TLS stacks, the socket
crate and the asynchronous runtime: `reqwest`, `hyper`, `h2`, `ureq`, `minreq`, `isahc`,
`attohttpc`, `curl`, `curl-sys`, `openssl`, `native-tls`, `rustls`, `socket2` and `tokio`.

A test checks the binary too (`duscope/tests/symbols.rs`): the duscope binary CI builds imports
no C library call that opens a socket other than a local pair, gives one an address or takes
connections on one, and none that resolves a name. CI checks the debug binary in its test jobs,
the release binary in its platform job and the `pixels` build in its own, on macOS and Linux.
The test cannot see a system call made without the C library, a call looked up by name while
the binary runs, or a program the binary starts. The Linux release archives' binaries link the
C library statically (musl) and import none of its calls by name, so the test, which refuses
such a binary rather than pass it, checks the same code linked against glibc. A socket the
process is given, inherited from its parent or received over a Unix-domain socket, is outside it
too: the calls that move data on a socket stay allowed, as the pair below needs them.

The one socket it opens is local: while `view` or `scan -i` runs, the terminal library's event
reader (crossterm's) opens a pair of Unix-domain sockets connected only to each other, through
which its signal handler tells the event loop that the window was resized. The pair has no
address, never leaves the process and closes when it exits (DEV-70).

## Security releases

A confirmed vulnerability is fixed like this. The full procedure is in
[RELEASING.md](docs/RELEASING.md#security-releases).

1. The private report becomes a draft GitHub security advisory (GHSA). The fix is made in the
   advisory's temporary private fork, and the reporter is invited to review it.
2. Before 1.0, a CVE is requested through GitHub, from the advisory, only when the maintainer
   chooses to; otherwise the advisory has none. From 1.0 on, a CVE is considered for each
   vulnerability found.
3. The fix ships as a patch release of the latest minor, whose changelog holds fixes alone
   ([Patch releases](docs/RELEASING.md#patch-releases)): from `main` when no other change waits
   there to be released, and otherwise from a branch made from the latest release, so that the
   patch carries no other change.
4. The advisory is published with the release, with a CVE or without, before 1.0 and after.
   Published, it reaches Dependabot, OSV and the common scanners for `duscope`.
5. Before 1.0, no `RUSTSEC` advisory is filed: the GitHub advisory alone stands. From 1.0 on,
   one is considered for each vulnerability that affects a library crate (`duscope-core`,
   `duscope-walk`, `duscope-treemap`, `duscope-tui`, `duscope-mcp`) with dependents of its own,
   crates outside duscope's that depend on it on crates.io, so that `cargo audit` reports it to
   them; it names the CVE as an alias where there is one.
