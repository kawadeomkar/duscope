# duscope over MCP

`duscope mcp` is a [Model Context Protocol](https://modelcontextprotocol.io)
server on stdin and stdout: an AI client can scan a directory and ask what is in
it. It answers from the same saved scans, in the same JSON envelope, as the
command line, and, like the rest of the binary, opens no network socket.

Install the binary first ([README](../README.md#install)), v0.3.0 or later:
v0.2.0's `duscope mcp` lists no tools.

## The `--roots` rule

`--roots` is required, and every recipe below passes it. It names the
directories the client may reach, and it can be given several:
`--roots ~/dev ~/Downloads`. The recipes use `~`; narrower is safer.

- A path outside the roots is refused with `refused_path`, as is any path
  holding `..`. The refusal names the path as it was sent and says only that
  it is outside the roots: not what it resolves to, nor whether anything is
  there. At debug level (`duscope mcp --debug`, or `DUSCOPE_LOG` or `RUST_LOG`
  set to `debug`) the server logs where it led, for the person setting up
  `--roots`.
- A path is walked from `/` one part at a time, through descriptors, and
  each symbolic link on it is read where it lies and its target walked in its
  place. Every part that is not a link must lie under a root, above one, or
  on the way to one as it was given: the path is refused at the first that
  does not, before anything below it is looked at. So a link inside a root
  that leads out of it is refused, whether or not what it leads to exists,
  and so is every path below it. `duscope_explain` alone takes a link in a
  root, wherever it leads, as the last part of its path, and explains the link itself, as on the command
  line, from its own `lstat`: what it leads to is never read, and the reply
  names only the link. A path that leads into a root may still be refused for
  what it passes: a link outside the roots that leads to a root or into one
  (unless it lies directly in a directory above a root or on the way to one
  as given), a link in a root that goes out and comes back in, as `npm link`
  makes. To read such a path, give the root in that spelling too,
  `--roots ~/proj` beside or in place of the directory it leads to: each
  spelling's way is recorded, and the root is kept once. A root that lies
  under another, given beside it or reached through such a spelling, is
  dropped as the server starts: the outer root holds all it holds, a tool
  called without a path reads the outer root, and `duscope_delete` still
  refuses to move either. `--roots .` also records the way `$PWD` names the
  working directory by, where the shell reached it through a link.
- A part that is not there, a link that leads nowhere, in a loop or past the
  links the system follows in one path (32 on macOS, 40 on Linux), and a link
  to a file where the path goes on below it, end the walk: the path is read
  as written from there, and what is left of it is held to the roots by name.
- It is resolved once: the tool reads the path as it was resolved then. Where a
  directory on it has become a symbolic link or a file by the time a tool that
  reads the tree itself opens it (`duscope_explain`, `duscope_schema`,
  `duscope_scan`, `duscope_delete`), the call fails with `path_changed`, reads
  nothing past it, and saves or moves nothing; call again with the path as it
  is now. A directory on it that is gone reads as nothing there: explain then
  answers from the saved scan, and schema with `scan_not_found`. Once
  `duscope_scan` or `duscope_delete` holds the directory it measures, it reads
  that directory, whatever the path leads to after. The other tools read the
  saved scan at the path as it was resolved, and `duscope_caches` reads one
  thing of the tree too: the first 43 bytes of each `CACHEDIR.TAG` the scan
  found, as the file is now, opened through each directory on the way with no
  link followed; a tag it cannot read so confirms no cache.
- A saved scan of a directory under a root is visible as it is; one of a
  directory above a root is read at that root; any other is invisible, whether
  named by id or not. So is a scan taken with `--follow-symlinks`, wherever
  its root lies: below a link within its root it holds the tree the link
  leads to, which the roots may not hold. `duscope_scans` does not list it,
  and a tool that names it gets `scan_not_found`; scan again without the
  flag for the tools to read it. With `/` among the roots nothing lies
  outside them, and such a scan reads as any other. A scan imported with
  `duscope import` is read as its root says, whatever the tool that made it
  measured: an import records no `--follow-symlinks`, so an export of a scan
  that followed links, imported again, is read as any scan of its root, the
  trees its links led to included. No tool imports. An import's root is
  saved without `.` or `..`, resolved by name (`<root>/a/../b` is saved as
  `<root>/b`), and judged by that name. A
  `cursor` pages only a saved scan the roots show, by its whole id, as the
  server wrote it: any other cursor, whatever it names, a prefix of an id
  among them, is refused with `invalid_cursor`, the same refusal for each.
  With no `scan_id`, or `latest`, every tool reads the same saved scan: the
  newest that the roots show and that holds the path, whatever options it
  was taken with (`--exclude`, `-x`, `--attrs`, clones), an import aside.
  A scan that listed the path and left it out (an excluded directory) does
  not hold it, and an older one is read. `duscope_query` and
  `duscope_schema`, which read a whole scan, take it among the scans of a
  root or of a directory under one; `duscope_stale` with `atime`, which
  needs access times, among the scans taken with `--attrs full`. The tool
  names the scan to its verb by its id, so where it was taken with other
  options than the verb would scan with, the result is that scan's, as with
  `--scan` on the command line, where `latest` takes only a scan with the
  command's options.
- A result read at a path names the excluded directories (`scan.excluded`) and
  the volumes (`scan.volumes`) within that path alone: no excluded directory
  outside a root, and of the volumes those the root lies on, each at its own
  mount point, which may lie outside it (macOS's `/System/Volumes/Data` for a
  root under `/Users`). The scan's root, above the root, and its totals stay
  whole. Its `root_as_given` is the spelling the scan was started with only
  where the server would read that spelling as a path sent to a tool, by the
  rules above, and reach the scan's root by it. Any other is shown as the
  scan's `root`: every relative spelling and every one with `..`, one
  through a directory the walk refuses (a link elsewhere that leads to the
  root, a link out of the roots and back in), and one that no longer leads
  to the root (a link on the way removed since). With `/` among the roots,
  every spelling is shown.
- `duscope_query` reads no `scan_meta`, whose `options` name the files a
  scan read excludes from and whose `root_as_given` is the root as typed,
  either of which may lie outside the roots: a statement that reads it is
  refused with `sql_denied`. The result's `scan` block gives what the tools
  show of it. With `/` among the roots, alone or beside others, nothing lies
  outside them, and it reads `scan_meta` as the command line does.

## Register it

Each client takes one line.

### Claude Code

```sh
claude mcp add --transport stdio duscope -- duscope mcp --roots ~
```

### Codex CLI

```sh
codex mcp add duscope -- duscope mcp --roots ~
```

This writes `[mcp_servers.duscope]` to `~/.codex/config.toml`.

### Gemini CLI

```sh
gemini mcp add --scope user duscope duscope mcp -- --roots ~
```

## The tools

The server lists them in this order; a test holds this list to its `tools/list`.

- `duscope_by_type`: The bytes under a path in a saved scan by kind of file (video, archives, code, …), largest first, with each kind's largest files.
- `duscope_caches`: The regenerable caches under a path in a saved scan (node_modules, target, .venv, build caches, …), largest first, with what regenerates each, or one row per project; paged with cursor.
- `duscope_diff`: What changed between two saved scans of one tree, under a path: the entries added, removed, and grown or shrunk, largest change first, with the totals.
- `duscope_explain`: The facts about one file or directory: its kind and sizes, the bytes deleting it would free now (hard links and clones that keep data elsewhere left out), the cache rule it matches, and whether git ignores it; from a saved scan, or the path as it is now.
- `duscope_query`: One read-only SQL SELECT over a saved scan's tables, which duscope_schema lists, in the command line's sandbox: 25 rows without a LIMIT, 10000 at most, 5 seconds. Reads a scan of a root or of a directory under one.
- `duscope_scan`: Scan a directory under the roots and save the scan: its scan_id, totals and largest directories. The other tools read saved scans, so call this first; with max_age, a recent scan of the directory is returned instead of scanning again.
- `duscope_scans`: The saved scans of directories under the roots, newest first: each one's scan_id, root, times, attributes, entry count and totals.
- `duscope_schema`: The index's tables and columns, for duscope_query, with each table's rows in a saved scan; or, with envelope, a verb's output as JSON Schema.
- `duscope_stale`: Large files under a path in a saved scan neither modified nor changed (ctime) for a long time (by default 10 MB and 180 days), largest first; paged with cursor. A file restored, or copied with its times kept, has a new change time and is not listed: for the modification time alone, use duscope_top with files and older_than.
- `duscope_summary`: Totals under a path in a saved scan: bytes on disk and apparent, files, directories, errors, the volumes, and the bytes no entry accounts for.
- `duscope_top`: The largest directories, or files, under a path in a saved scan, largest first; narrowed by depth, size, modification time and glob, and paged with cursor.

A result is its verb's `--json` envelope byte for byte, so its hints (a warning's or the
error's `hint`, and `next`) name the command a person would type; the errors `duscope_delete`
meets most are the exception, below. A tool takes each flag it
exposes as the parameter of the same name in snake case, `--min-size` as `min_size`;
[`schemas/mcp/MAPPING.md`](../schemas/mcp/MAPPING.md) lists each tool's, and the flags it leaves
out with the reason. The `--strict` that a `partial_read` warning's hint offers is `strict` in
`duscope_top`, `duscope_by_type`, `duscope_stale` and `duscope_caches`.

`duscope mcp` is read-only unless started with `--allow-delete`, which adds one tool,
`duscope_delete`. It moves entries under `--roots` to the Trash, never deletes them permanently,
and cannot move a root itself. Each item names its `path`, the `handle` `duscope_explain` gave for
it, and `expect_bytes`, the bytes the entry should free: its `frees_bytes` from a dry-run plan, or
`freeable_now_bytes`; a figure off by more than 1% refuses the item, and so does a directory no
saved scan measured whole (made since it, or holding a directory it did not enter) or that could
not be read whole, whatever its figure. An entry that changed since the saved scan fails the call
(`path_changed`): scan it again, then explain it again. A call
is a dry run unless `dry_run` is `false`, and one refused item stops the whole call. The tool is marked
`_meta["anthropic/requiresUserInteraction"]: true`; a client that honours it asks before every
call. Rows `duscope_stale` found with `atime` are not yet a list to delete: read its
`atime_unreliable` warning first, which says where a read may not have moved a file's access time.

A handle is opaque: the `path` beside it is what the person approving the call reads, so it must
be the path the handle names, byte for byte, as `duscope_explain` printed it (`query.path`). An
item whose `path` is another entry's, or the same entry's in another spelling (another case, a
trailing slash, a `..`), refuses the whole call with `usage` before anything is planned; the
message names the item by its place (`items[1].path`) and the path as sent. A handle whose path is
not UTF-8, which no argument can spell, is refused with `refused_path`: such an entry is removed
with `duscope clean` in a terminal, or in `duscope view`. The dry run's text names the items' paths,
as many of the first ten as fit in its 600 characters, as the text block writes them, and how many
more, and the tool's description and that text say what the agent briefing says for `clean`: show
the plan to the person, and only on their explicit yes call again with `dry_run` set to `false`.

Over MCP, the person who says yes is the client's approval prompt: duscope deletes nothing on its
own, and asks the client to have a person confirm each call, but cannot tell whether one did. A
client that does not ask, or that approves the tool by itself (an allow list, a mode that approves
every tool), removes that check, and the call moves what its items name. Whether a given client
asks has not been observed in a test environment; the Claude Code smoke test has a leg that
allows the tool and records what the client does.

A refused item stops the call before anything moves, and the tool takes no `skip_refused` to move
the others. Under a tool call the `refused_path` error's message names the refused items by their
place in `items`, with each one's reason (`items[99] (symlink)`, the first ten and how many more),
since a result past `--max-chars` leaves out the plan's last items, and its hint says to call the
tool again without them.

Under a tool call, the hints of these errors name tool calls, not `duscope clean`'s flags:
`refused_path`'s, as above; `trash_unavailable`'s, where an item's volume has no Trash the tool can
use, says so and leaves the entry to the person, where the command line's names `--permanent`;
`scan_not_found`'s, where no saved scan holds the first item, names `duscope_scan`, where the
command line's names `--save` and `--scan`; and `path_changed`'s names `duscope_scan` and
`duscope_explain`, where the command line's names `duscope rescan` and `--json`. Other hints a
call can meet still name a command: the plan's warnings `changed_since_scan` and
`index_untouched` name the command that measures the tree again (`duscope rescan`, or
`duscope scan --save`); a handle whose saved scan has been removed since is `scan_not_found`
with the command that lists the saved scans; and a few errors say to run `duscope clean` again
once a directory is readable or a volume is unmounted. They send the agent to a shell, where the person's own approval of a shell
command and the Trash still apply. None names `--permanent`, `--skip-refused` or `--yes`.

A refused item's path is quoted, and a path that takes more than 160 of the text block's characters,
as it writes them, is shown by its start and its end, so that the reason and the hint always fit
the text block's 600 characters.

## Limits

The server runs one call at a time; the rest wait in order. A client that sends requests faster
than they finish meets these limits:

- A message is at most 1 MiB; a longer line is refused (`-32600`) and skipped, unread. Every
  tool's largest request fits while JSON writes its strings as they are: a `duscope_delete` of
  100 items of ASCII paths up to the 4,096 bytes a path may take, with their handles, is about
  973 KB. Paths whose characters JSON escapes (a quote or a backslash in two bytes, a control
  character in six) can pass the bound; the request is then refused whole (`-32600`) before
  anything is planned, and the client should split it into several calls.
- A message holds at most 131,072 JSON values and 65,536 JSON objects: every number, string,
  `true`, `false`, `null`, array and object counts one value, at any depth, and an object counts
  among the objects too. A line past either is refused as it is read (`-32600`, with the
  request's id, its `data` giving `max_message_values` and `max_message_objects`), and none of
  it is kept. Every tool's largest request holds a few thousand values and about a hundred
  objects at most.
- A request's id is a string or an integer. A number written with a fraction or an exponent
  (`1e2`, `100.0`), or as `-0`, is read as a float, and is taken as an integer when that float is
  a whole number of at most 2^50 (1,125,899,906,842,624) either way, the range in which a whole
  float read is the whole number written: the answer gives the id back in integer form (`100`,
  `0`), and a cancellation may name the request either way. A whole number written as `N.0` or
  `Ne0` always reads as itself; written with more digits than it needs (`1125899906842622.00`),
  it may read as a fraction, and be refused. Any other number is refused (`-32600`, without an
  id): a fraction, a float past 2^50, which may be another number rounded to it as it was read,
  and an integer past the 64-bit range. An integer written as one is taken as sent. A number
  written with more digits than a float holds is read as the float nearest it
  (`100.0000000000000001` as 100).
- At most 64 requests, holding 32 MiB between them once parsed, ids included, wait behind the
  running call. A request past either is not queued and never runs: it is answered at once with
  the JSON-RPC error `-31000` ("the server is busy"), whose `data` gives `max_queued_requests` and
  `max_queued_bytes`. Send it again once some of the requests before it are answered. `ping`,
  `tools/list`, `server/discover` and cancellations are read and handled at once, even then.
- A path is at most 4096 bytes, as named and once resolved: the cap applies to the path the
  server resolves, in the system's spelling, so a path under macOS's `/tmp`, which resolves to
  `/private/tmp`, costs 8 bytes more than it is named with. A longer one is refused with
  `refused_path`, and a path that leads outside the roots is refused as outside them,
  whatever its length.
- `duscope_scan` has 10 minutes and the other tools 30 seconds, counted from before the call's
  arguments are checked; a call past its deadline is answered `deadline_exceeded`, and a call
  whose tool returned by its deadline is answered with its result, however late the answer is
  written. A scan past its deadline, or cancelled (`notifications/cancelled`, which gets no
  answer), stops whether it is reading the tree or saving the scan, and saves nothing, unless
  the saved scan has taken its name by then: that is the scan's point of no return, after which
  the call is answered with the scan, its deadline and a cancellation ignored, as the protocol
  allows for a request that can no longer be cancelled.
- `duscope_query`'s statement has 5 seconds, and is answered `sql_timeout` past them. It is
  interrupted then, which ends it within a tenth of a second wherever SQLite can stop it, as
  measured (14.8 ms past the deadline at most, with a busy loop on every core of a Linux x86_64
  host; [SECURITY.md](../SECURITY.md#limits-on-memory-and-time)), so the next call runs at once.
  Only a function's call under way runs to its end first, and with one the statement can run on
  after that answer for several minutes, up to about eight on arm64 macOS and fifteen on Linux
  x86_64, holding memory under a limit that every tool shares, so each later call waits for it
  to end before it runs, within its own deadline. A call still waiting at its deadline, even a
  scan, is answered `deadline_exceeded`, saying it did not run. A waiting call is cancelled as a
  running one is; the end of the input leaves it waiting, as it leaves a running call running.
- `duscope_query`'s answer, its rows, column names and the statement it repeats, takes at most
  16 MiB as JSON writes it, escaped text and base64 counted as written (a control character in
  six bytes, a BLOB's three bytes in four, a quote in two). Past that the statement is refused
  with `sql_denied`, as on the command line.
- A tool's result stays within the `maxResultSizeChars` every tool declares, the server's
  `--max-chars` (24,000 by default), counted as a client counts it: in UTF-16 code units of the
  result's JSON. An envelope longer than `--max-chars` less 1,000, the share the result's text
  and wrapping keep, goes to a file in the index directory's `out/`, for every tool, those that
  answer with one object included (`duscope_summary`, `duscope_explain`, `duscope_schema`). The
  result then holds the spilled envelope: the file's path, rows and bytes, and a `preview` of the
  first rows that fit, at most five. When the first row alone does not fit, its longest values
  are cut short, or the row is left out, and `preview_truncated` says so. An error is never
  spilled: a failed `duscope_delete` leaves out its plan's last items until it fits, keeping the
  first whole, and the text block says how many; an error's message and hint are cut to fit. The
  text block is at most 600 characters. Under `--max-chars 0` nothing spills and no size is
  declared. Claude Code takes at most 500,000 characters: a larger `--max-chars` is applied and
  declared as 500,000, and the server says so in its log as it starts. A `--max-chars` under
  about 2,000 cannot hold the short envelope itself, which names the file twice, and its result
  passes the size declared.
- The server bounds what its tools leave in the index directory, as it starts and after each
  call. Of its spill files, named `<scan>-mcp-<verb>-<time>.json`, it keeps the newest 16, within
  64 MiB together; the newest always stays, whatever its size (`duscope_query`'s holds 16 MiB of
  answer at most, another tool's the paths it lists). Of the scans `duscope_scan` saved, each
  marked by an empty file named for its id in the index directory's `mcp/`, it keeps the newest
  8, and removes the others with their marks. A scan saved from a shell has no mark and a spill
  made from a shell no `mcp-`: the server never removes either; `scans --prune` does, as before.
  Servers that share an index directory share these bounds.

## If the server stops

The tools run in the server's own process, so a bug that makes duscope panic ends the server.
Before it ends, it answers the call that was running and every request waiting behind it: each
call with a JSON-RPC internal error (`-32603`) saying the server is stopping, which a call that
never ran says too. A call that had begun to change something when the panic came, such as a
`duscope_delete` moving entries, says that some of the change may be done; `duscope_explain`
shows what is still there. The client starts the server again; the panic's message is in the
server's log, on stderr. Those answers are written only if the output comes free within a tenth
of a second: when the client has stopped reading and a write to it waits, they are lost, a
request whose answer could not be written gets none and nor does any after it, and the last
line the client reads may end part way, the rest of the write it was.

This holds for a build that aborts on a panic, as every release does. The build that
`cargo install duscope` makes unwinds instead: there a panic in a tool's verb is answered with an
internal error (`-32603`) that says the verb panicked, not that the server is stopping, with the
same words for a call that had begun to change something, and the server goes on to the next
request.

The log holds warnings by default; `-q` keeps errors alone, `-v` adds what the server does, and
`--debug` every message read and written; without one of them, `DUSCOPE_LOG` or `RUST_LOG` sets
it, as for every verb. A client that does not read stderr does not stall the server: a log line
waits at most a second to be written, and while stderr goes unread the server keeps up to 64 KiB
of lines and drops the rest, then says how many it dropped once stderr is read again (`duscope:
warn: dropped 12 log records: stderr was not read`). A client should still read stderr, or send
it to a file: what is dropped is lost.
`--log-level`, which set it before, still works until the next minor
release, with a `deprecated_flag` warning at start. Nothing but protocol messages goes to stdout,
so the server refuses the output flags that name a format, a file or fields (`--json`, `--plain`,
`--format`, `-o`, `--fields`, `--detail`, `--header`, `-0`); `--max-chars` caps its results.

## Ask before `duscope clean`

The MCP tools above read and scan. An agent with a shell can still run
`duscope clean --yes` itself. This [Claude Code
hook](https://code.claude.com/docs/en/hooks) asks you first whenever a Bash
command starts with `duscope clean`. It goes in `~/.claude/settings.json`, or
in a project's `.claude/settings.json`:

```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          {
            "type": "command",
            "if": "Bash(duscope clean *)",
            "command": "echo '{\"hookSpecificOutput\":{\"hookEventName\":\"PreToolUse\",\"permissionDecision\":\"ask\",\"permissionDecisionReason\":\"duscope clean removes files\"}}'"
          }
        ]
      }
    ]
  }
}
```

The hook matches the command's text, so it is a prompt, not a guarantee: it
does not see `duscope clean` behind a global flag (`duscope -q clean …`), a
pipe, a script or another name for the binary. An agent that must never delete
files should not have a shell that can run `duscope clean --yes` at all.

## The registry manifest

[`server.json`](../server.json) describes the server to the
[MCP Registry](https://registry.modelcontextprotocol.io) under the name
`io.github.kawadeomkar/duscope`: the `duscope` crate from crates.io, run as
`duscope mcp --roots <DIR>` over stdio. The server is not listed in the registry
yet.
