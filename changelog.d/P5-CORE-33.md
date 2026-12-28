### Changed

- `diff` of two saved scans looks up each entry once as it walks them, where it looked up a file twice and a directory four times: two scans of an unchanged tree of a million entries (875,000 files in 125,001 directories) compare in 0.94-0.97 s, against 0.99-1.00 s before (`duscope diff A A2 --json` on macOS, release build, warm cache, the medians of two rounds of 5 runs).
