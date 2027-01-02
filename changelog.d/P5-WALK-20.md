### Changed

- On Linux, a scan of a folder other than `/`, from a shell or through `duscope mcp`, no longer reads the system's mount table up to two times more for each mount below the folder. While no mount changes, a scan that follows no symbolic links reads it twice: for 1,600 mounts, 2 times where it was 3,202.
