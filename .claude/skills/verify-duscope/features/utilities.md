# utilities

The verbs below have no recipe yet; each is mapped later in its own file, in the shape of the
others. Until then drive one the way [scan](./scan.md) drives its verb: through `cli.sh`, on the
run's tree, with `--json` where it takes it, and prove its end state by a second, read-only view.

- `scans`: lists the saved scans in the index directory (the other recipes use it as proof).
- `rescan`: scans a saved scan's root again, with the options it was scanned with, and saves it.
- `export`: writes a saved scan for other tools, ncdu's JSON or GrandPerspective's `.gpscan` (`-o FILE` inside the run root).
- `import`: saves a tree that ncdu, gdu or GrandPerspective wrote as a scan.
- `render`: draws the treemap as a picture, SVG or PNG, at any size (`-o FILE` inside the run root).
- `schema`: prints the index's tables and columns, and each verb's envelope schema.
- `agent`: prints the briefing an AI agent reads before it uses duscope; writes nothing.
- `man`: prints the manual page, in roff, to stdout.
- `completions`: prints the completion script for a shell to stdout.
