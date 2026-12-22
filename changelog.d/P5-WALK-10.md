### Security

- On Linux, the viewer's `o` hands `xdg-open` the folder holding the selection only when that folder is a directory as the key is pressed and its path holds no `..`; otherwise, when the file manager cannot show the selection, nothing is opened. A tree changed since the scan, or a saved or imported scan, could make that folder a file, and `xdg-open` then opened the file with its default application, as a double-click would. On macOS `o` runs `open -R`, which only reveals, and is unchanged.
