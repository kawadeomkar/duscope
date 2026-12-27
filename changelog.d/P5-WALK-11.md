### Fixed

- On Linux, `clean` no longer takes a relative `XDG_DATA_HOME` or `HOME` as the place of the home Trash, which made the Trash wherever the command ran: a value that is not an absolute path names no home Trash, as the XDG Base Directory specification asks. Where neither names one, `clean` now moves each item to its volume's own Trash, where it refused every item as `trash_unavailable`.

### Security

- On Linux, a volume's own Trash (`.Trash/<uid>` or `.Trash-<uid>` at its top folder) is reached through the folders `clean` opened on the way to the item, one at a time and never through a symbolic link, where it was found and made by its path: a folder on the item's path swapped for a link while `clean` ran could lead the move into a folder of another's choosing on that volume. That Trash, and its `files` and `info`, are now used only when they are the user's and no one else may write them; one that others may write, which another program may have made so, could take another user's entries or `.trashinfo` files that send an item, when it is put back, where they say. The item stays where it is (`trash_unavailable`), with a message that says why.
