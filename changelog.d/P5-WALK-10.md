### Security

- On Linux, the viewer's `o` no longer starts `xdg-open` when the file manager does not show the selection (no session bus, no owner of `org.freedesktop.FileManager1`, an error reply): it asks the file manager over D-Bus and starts nothing else. `xdg-open` was handed the folder holding the selection, which a tree changed since the scan, or a saved or imported scan, could make a file, and `xdg-open` then opened that file with its default application, as a double-click would; a folder's path could also be read as another path by `xdg-open` or the program it handed the folder to, and the default handler of folders need not be a file manager. On macOS `o` runs `open -R`, which only reveals, as before.

### Changed

- Where the file manager does not show the selection (on macOS, `open -R` finding nothing at the path), the viewer's key line shows the path of the folder holding it, `not shown · folder <path>`, until the next key, to open by hand: each control character as its escape, as names are shown, and a path longer than the line cut from the front, its end shown.
