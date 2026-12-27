### Fixed

- `clean`'s plan, and so `duscope_delete`, its dry run and the viewer's mark pane, no longer reads a whole table of the saved scan once for each hard-link or clone group under its items: it reads the tables of links and of clones once each. A `node_modules` whose 40,000 files are hard links into pnpm's store took 21 s to plan on a recent Mac, where scanning it took 0.15 s; it now takes 0.09 s.
- A plan given up on (a `duscope_delete` call past its deadline or cancelled, the mark pane closed) now also stops while it counts those groups, where it ran on to its end and, under `duscope mcp`, kept every later call waiting.
