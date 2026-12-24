### Security

- `import` held a gzipped export to the 1 GiB it decompresses to, but not to the tree those bytes describe, and an export read from a pipe or anything else that is not a regular file (`import -`) to nothing at all: a gzipped file of 2 MB that someone else made could make it hold some 15 GiB of memory, and one long tag, text or string in a gzipped file of under 2 MB up to 2 GiB. It now holds a gzipped export, and any input that is not a regular file, to 8,388,608 entries and 4,096 levels besides the 1 GiB, each GrandPerspective tag, text and element name, gzipped or not, to a bound (2 MiB for a tag with its attributes, a comment or a text, 256 bytes for an element's name, and 4,096 levels of the elements it passes over), and each ncdu or gdu string to its bound whatever its escapes, and refuses an export past them with `usage` before anything is saved. (GHSA-gg8w-j3r8-jhxc)

### Changed

- `import` holds a tree read from a pipe, or from anything else that is not a regular file (`import -` at the end of a pipe, a FIFO), to the limits of a gzipped file, gzipped or not: 1 GiB read, 8,388,608 entries and 4,096 levels. 0.4.0 held such an input to nothing: decompressed into `import -` through a pipe, a gzipped file of 2 MB that decompresses to a chain of 71.6 million directories made it hold more than 3 GiB, as it did gzipped. A regular file is held by its size, as before. So a real export past these limits, which 0.4.0 imported from a pipe, is now refused there, as a gzipped one is: `ncdu -o- /data | duscope import -` of a disk of more than 8,388,608 entries fails with `usage`, its hint saying to import the export saved to a file, not gzipped.

### Fixed

- A refusal past `import`'s limits hinted at `--format`, for an agent, which could not help; it now hints at importing the export saved to a file, not gzipped, if the person trusts it, and its `fixable_by` is `user`: whether to lift a limit, and let a small download take memory by the tree it describes, is the person's to choose.
- `import` holds a string of an ncdu or gdu file to its bound and one character as it reads it, whatever its escapes. 0.4.0 decoded a run of `\u` escapes of lone surrogates whole before it held the string to its bound, so that one string held half what the file held: a name of 1 GiB of them, from a gzip of 1.6 MB, held 519 MiB, and now is refused holding 11 MiB.
