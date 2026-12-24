### Changed

- `import` refuses a file in which a name takes more than 1 KiB, or the tree's root more than 4 KiB of path (as the file gives it, and once a relative one is joined to the working directory), with `usage` (exit 2) naming the length and the limit, and saves nothing. These are the most a saved scan is read with; 0.4.0's `import` took names of up to 64 KiB and a root of any length.
