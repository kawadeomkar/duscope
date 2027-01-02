### Changed

- On Linux, a scan of a folder other than `/`, from a shell or through `duscope mcp`, no longer reads the system's mount table up to two times more for each mount below the folder. A scan of a folder with 1,600 mounts below it, where no mount changes and no symbolic link is followed, reads it 2 times where it was 3,202.
