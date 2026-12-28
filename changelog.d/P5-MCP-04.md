### Changed

- An MCP message holds at most 131,072 JSON values (every number, string, `true`, `false`, `null`, array and object, at any depth) and 65,536 JSON objects; a line past either is refused as it is read (`-32600`, with the request's id, its `data` giving `max_message_values` and `max_message_objects`), and none of it is kept. Every tool's largest request holds a few thousand values and about a hundred objects.
- An MCP request's id written with a fraction or an exponent (`1e2`, `100.0`), or as `-0`, is taken as an integer when it reads as a whole number of at most 2^50 either way, as one written `N.0` or `Ne0` always does (one written with more digits than it needs, such as `1125899906842622.00`, may read as a fraction and be refused), and the answer gives it back in integer form (`100`, `0`); it was refused (`-32600`, without an id), as a float past 2^50 still is.
- `duscope mcp` writes its log from a thread of its own: a client that never reads stderr no longer stalls the server. A log line waits at most a second, and while stderr goes unread the server keeps up to 64 KiB of lines, drops the rest, and says how many it dropped once stderr is read again (`duscope: warn: dropped 12 log records: stderr was not read`).
- A `duscope_scan` call's point of no return is the moment the saved scan takes its name: a cancellation or the deadline that comes after it is ignored, and the call is answered with the scan.

### Fixed

- A client sending one large MCP message after another, each a flat array of half a million numbers, left the server holding about 1 GB on macOS, which its allocator kept once the messages were freed; a message is now freed before the answer to its finished call is written, and 64 at the limits peak at about 59 MiB on arm64 macOS.
- A tool call whose verb returned before its deadline was answered `deadline_exceeded` when the server, at the deadline, was still busy sending the call's progress to a client slow to read it; it is answered with its result.
- A scan saved by a tool call cancelled, or past its deadline, after the saved scan had taken its name was reported as not saved, or the call went unanswered, though the scan was there.
- Shortening a tool's result to fit `--max-chars` could panic on a string holding non-ASCII text under a key ending in `_raw` or named `$bytes`; such a string is cut at a character boundary unless it is base64.
- docs/mcp.md says which answers can overtake answers owed to earlier calls, and that the answers the server writes before a panic ends it are lost when the client has stopped reading.
