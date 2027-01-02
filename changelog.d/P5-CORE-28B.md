### Changed

- An item refused only as the plan is made again after the answer reads in the viewer's pane as any refused item does: `action` `refused`, its `reason`, and no `outcome`, with the `error` it had, and the plan's totals leave it out. `clean` says which item it is and why, as it did, and the run fails with `refused_path`; the other items go.
- `duscope_delete`'s `expectation_mismatch` names every item that frees other than the client expected by its place in `items`, the first ten and how many more, where it named one path.

### Fixed

- An item that could not be read whole, so that what it frees is not known, is held by its own bytes on disk as the plan is made again after the answer: what was added to it while the question waited went with it unasked. Past 1% of them, nothing moves and the message names the item.
- A file with a link in a folder the scan's excludes left out and another beside it in the same item is counted once in what `clean` says the item frees, whichever link is read first. It could count twice, and a plan made again after the answer could then stop as changed though nothing had.
- With `--expect-bytes`, the message of a plan that changed while the question waited gives what the plan showed as its first figure, where it gave what the items left now had freed.
