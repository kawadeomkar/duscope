### Changed

- `--permanent` refuses a folder that has more than one link (HFS+, macOS) when it comes to it too, as the plan does: the item fails with `refused_path`, and the folder stays, with the folders above it in the item.
- An item refused only as the plan is made again after the answer reads in the viewer's pane as any refused item does: `action` `refused`, its `reason`, and no `outcome`, with the `error` it had, and the plan's totals leave it out. `clean` says which item it is and why, as it did, and the run fails with `refused_path`; the other items go.
- `duscope_delete`'s `expectation_mismatch` names every item that frees other than the client expected by its place in `items`, the first ten and how many more, where it named one path.

### Fixed

- `clean` refuses a plan when what it reads of the saved scan is damaged: `index_corrupt`, exit 5, with `--yes` and `--permanent`, and through `duscope_delete`. So it does where the scan has no row for an item, and the item's folder shows that one is missing or the item's handle was read from that scan, and where the scan's tables do not agree on a file's links.
- A row of a saved scan that gives a file a size below 0, or a `charged` that is neither 0 nor 1, fails with `index_corrupt` a verb that reads the file's entry, and so does a directory's `errors` that is no error number, for `clean` and `explain`. `export` and `query` give what is stored, and `by-type` can add it up.
- `explain PATH` fails with `index_corrupt`, exit 5, where the saved scan cannot be read, as the list verbs do, and so does `duscope_explain`.
- `scans --check` refuses a `charged` that is neither 0 nor 1, and an `errors` that is no error number.
- An item that could not be read whole, so that what it frees is not known, is held by its own bytes on disk as the plan is made again after the answer: what was added to it while the question waited went with it unasked. Past 1% of them, nothing moves and the message names the item.
- A file with a link in a folder the scan's excludes left out and another beside it in the same item is counted once in what `clean` says the item frees, whichever link is read first. It could count twice, and a plan made again after the answer could then stop as changed though nothing had.
- With `--expect-bytes`, the message of a plan that changed while the question waited gives what the plan showed as its first figure, where it gave what the items left now had freed.
