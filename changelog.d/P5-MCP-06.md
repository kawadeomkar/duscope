### Changed

- `duscope mcp`: a root that lies under another root is dropped as the server starts, the outer root holding all it holds. A tool called without a path now reads that root, where it answered `usage` because two roots were given; `duscope_delete` still refuses to move either.
- `duscope mcp`: a `--max-chars` past 500,000, the most Claude Code takes, is applied and declared in `tools/list` as 500,000, and the server says so in its log; it was declared as given, past what the client takes.
- `duscope mcp`: the `depth` of `duscope_top` and `duscope_diff` has a `maximum` in its input schema, 4,294,967,295, the largest `--depth`, and `duscope_delete`'s `expect_bytes` one of 9,007,199,254,740,991, so a call past either is refused by the schema, before its verb runs.
- `duscope_explain` of a symbolic link under a root that leads within the roots describes the link itself, as `duscope explain` does, where it described what the link leads to; its handle names the link.
- The documentation no longer promises an output schema for each MCP tool (`schemas/mcp/<tool>.output.json`): a tool's `structuredContent` is its verb's `--json` envelope, byte for byte, which `schemas/envelope/<verb>.schema.json` describes.

### Fixed

- `duscope mcp` refused an integer argument written with a zero fraction, `"limit": 5.0` or `1e2`, which JSON Schema counts an integer; it now takes it, and its verb gets it in digits. An integer `enum` compares numbers by value alike.
- `duscope mcp`'s schema reader took `minLength` and `maxLength` on an array for an item count, which JSON Schema checks on a string alone; on anything but a string they are now refused when the tool is registered, as an unchecked keyword is.
- `duscope_explain` refused a symbolic link inside a root that leads out of the roots, which `duscope explain` describes from the command line. It now explains the link itself, from its own `lstat`, as the command line does: what it leads to is never read, and the reply names only the link. A path below such a link is refused as before.
