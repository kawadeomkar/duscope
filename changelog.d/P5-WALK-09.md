### Fixed

- `clean --permanent` takes memory in proportion to the depth of the tree it removes. It held the whole path of every directory on its way down, memory that grows with the square of the depth: about 465 MiB at the bottom of a chain of 3,000 directories of 100-byte names, and about 12 GiB for one of 10,000 directories of 255-byte names, enough to end the process part-way through the removal. It now holds their names, about 1 MiB for the first chain.
