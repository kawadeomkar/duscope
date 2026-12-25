### Fixed

- On macOS 26, `clean`, the viewer and `duscope_delete` answered `path_changed` for an item whose path is longer than 1,023 bytes, where they now say, as on macOS 27, that its path is too long for the Trash; the item stays where it is either way.
