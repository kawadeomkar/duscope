# mcp

`duscope mcp` is an MCP server on stdio: newline-framed JSON-RPC, protocol 2025-11-25. It offers
the verbs to an agent as tools, each answering with the verb's `--json` envelope as
`structuredContent`, confined to the roots given with `--roots`. Eleven tools by default; a server
started with `--allow-delete` adds `duscope_delete`, which moves items to the Trash and is a dry
run unless told otherwise.

## Sub-features

- `mcp-handshake` answers `initialize` with its protocol and `serverInfo` `duscope`.
- `mcp-list` lists the tools with their input schemas (`tools/list`): 11, or 12 with `--allow-delete`.
- `mcp-scan` scans a tree inside the roots and saves it: `duscope_scan` (it takes `root`).
- `mcp-read` reads saved scans: `duscope_top`, `duscope_by_type`, `duscope_stale`,
  `duscope_caches`, `duscope_summary`, `duscope_explain`, `duscope_diff`, `duscope_query`,
  `duscope_scans`, `duscope_schema`.
- `mcp-delete` plans, then moves, items named by path, `handle` and `expect_bytes`: `duscope_delete`.
- `mcp-confine` refuses a path outside the roots (`refused_path`, `… is outside the roots`).
- `mcp-usage` refuses an unknown or ill-typed argument with `usage`, naming the arguments it takes.

## How to get to it (user POV)

- An MCP client configured with `duscope mcp --roots PATH` (see `docs/mcp.md`).
- `duscope agent` prints the briefing an agent reads before it uses duscope (see [utilities](./utilities.md)).

## Driving it with verify-duscope

Preconditions:

- A fresh run root and `BIN` from `doctor.sh`. `--roots "$TREE"` always, and only it:
  `mcp-drive.py` refuses any other `--roots`. The server's index is the run's
  (`DUSCOPE_INDEX_DIR`).
- The delete steps need a saved scan of the tree: run **Scan, then read** (its `duscope_scan`)
  in the same run root first. Without one, `duscope_explain` gives `freeable_now_bytes` null
  (its evidence says no saved scan holds the path) and `duscope_delete` answers
  `scan_not_found` (clean plans from a saved scan).
- In `--call TOOL ARGS_JSON`, `@TREE@` stands for `$TREE`.

- **Handshake and list.** Run `"$V"/mcp-drive.py "$ROOT" list -- "$BIN" mcp --roots "$TREE"`.
  Exit 0; `list.summary.txt` gives `protocol 2025-11-25, server duscope …` (id 1) and
  `tools/list (id 2): 11 tools`.
- **Scan, then read.** Run
  `"$V"/mcp-drive.py "$ROOT" read --call duscope_scan '{"root":"@TREE@"}' --call duscope_top '{"path":"@TREE@","files":true}' --call duscope_summary '{"path":"@TREE@"}' -- "$BIN" mcp --roots "$TREE"`.
  Exit 0; id 3's `scan.id` is set and `$ROOT/index/scans/<id>.db` exists; id 4's
  `entries[0].name` `big.bin`; id 5's `result.file_count` 8. `read.jsonl` holds each answer
  with the `matched_id` it answered.
- **Every read tool.** Add, each as its own `--call`: `duscope_by_type '{"path":"@TREE@"}'`,
  `duscope_stale '{"path":"@TREE@","min_size":"100K"}'`,
  `duscope_caches '{"path":"@TREE@","min_size":"1K"}'`,
  `duscope_explain '{"path":"@TREE@/data/big.bin"}'`,
  `duscope_query '{"path":"@TREE@","sql":"SELECT count(*) FROM files"}'`,
  `duscope_scans '{}'`, `duscope_schema '{}'`. Each answers `isError` false; the query's
  `result.rows` is `[[8]]`.
- **Diff.** With two saved scans (see [diff](./diff.md) to change the tree between them):
  `duscope_diff '{"old":"OLD","new":"NEW","min_delta":"1K"}'` lists the same rows as the verb.
- **Outside the roots.** `--call-error duscope_summary '{"path":"/"}' refused_path`:
  the call answers `isError` true with that code; the driver exits 0 because the refusal was
  expected.
- **Delete, dry run.** Start the server with `--allow-delete` (the driver checks the build).
  First `--call duscope_explain '{"path":"@TREE@/app/node_modules"}'`; take
  `result.handle` and `result.freeable_now_bytes` from that answer in `NAME.jsonl`. Then, in a
  second drive, `--call duscope_delete '{"items":[{"path":"@TREE@/app/node_modules","handle":"H","expect_bytes":N}]}'`:
  `ok` true, `result.plan.items[0].action` `trash`, `trashed_count` 0; the folder stays.
- **Delete for real, macOS.** The same with `"dry_run":false`, as
  `--call-error duscope_delete '{…,"dry_run":false}' trash_unavailable`: refused by the guard,
  `items[0].outcome` `failed`, the folder stays.
- **Delete for real, Linux.** `--call duscope_delete '{…,"dry_run":false}'`: `ok` true,
  `trashed_count` 1, and the folder is in `$ROOT/xdg/data/Trash/files/`.

## Gotchas

- `duscope_scan` takes `root`, not `path`; a wrong name answers `usage` with the names it takes.
- A handle is valid across server processes of one run (its key is in the run's index), for
  fifteen minutes; `expect_bytes` must be within 1% of what the plan frees.
- `mcp-drive.py` refuses `--allow-delete` with a build other than debug, `--roots` other than
  `$TREE` alone, an `env` prefix, and a `duscope_delete` with `dry_run` false that names a path
  outside the run's tree (as written or resolved). Never start the server another way for a
  delete.
- The server writes its log to stderr (`NAME.stderr.txt`); stdout carries only JSON-RPC.
- `duscope_scan` leaves `$ROOT/index/mcp/<id>`, the mark of a scan the server made.
- The clock is pinned: every scan prints the same start, and a tool reading "the newest scan" takes
  the one saved last; pass `scan_id` for another.
- macOS and Linux answer the same tools; the delete's end state differs as above, and the
  envelopes' `fs_type` and directory sizes differ as in [scan](./scan.md).
