### Security

- On macOS, `clean`, the viewer and `duscope_delete` could move another item to the Trash than the planned one when a directory on its path was replaced meanwhile. The move is now held to the planned item, and on both systems a plan follows no symbolic link on the way to one (`path_changed`). When another entry takes the item's name in the instant before the move, that entry stays in the Trash and the item fails with a message that says to look there (`io_error`), but for one case that docs/limits.md describes. (GHSA-4cw8-8h4h-gcrg)

### Changed

- On macOS, `clean`, the viewer and `duscope_delete` no longer move an item to the Trash on a volume that cannot name a folder by its id, FAT32, exFAT and UDF among them: the item stays where it is (`trash_unavailable`), and Finder can still move it where the volume has a Trash. An item whose path is longer than 1,013 bytes (1,023 before macOS 15.2) stays too, with a message that its path is too long for the Trash.
- On macOS, `clean`, the viewer and `duscope_delete` leave an item that iCloud keeps in sync where it is (`trash_unavailable`): in iCloud Drive, and in Desktop and Documents when they are in iCloud. Moved by its folder's id, such an item would leave iCloud's folder for the account's Trash, downloaded first where only iCloud held its data. Finder moves it to iCloud's own Trash. An item of another file provider stays where macOS names that provider's own Trash for it, which depends on the provider. Where the home the user database records for the account cannot be found, every item stays for which macOS names a Trash other than a volume's own, or none, as it cannot be told from a provider's; where that home holds no Trash folder (`.Trash`), macOS names none for any item on the home's volume, and those stay; where it is a symbolic link, through which macOS sees no provider's folder, every item on the link's volume and on the volume it leads to stays. A folder that holds a provider's folder, such as `~/Library`, still moves with what it holds.

### Fixed

- `clean` with `--scan`, given a path on which a file stands where a directory should be, failed with `scan_not_found` (exit 3); it now fails with `path_changed` (exit 1), and a plan's `path_changed` for an item named by its path says to check the path and run `duscope clean` on what is there now.
- On Linux, the messages of `clean`, the viewer and `duscope_delete` about the Trash named a path in the Trash, or where the item's volume is mounted; they now name the item alone, and when what was moved in an item's place could not be moved back, the message says to look in the Trash.
- `duscope_delete`'s refusal of an item that has a volume mounted in it named the mount point; it now names the item.
