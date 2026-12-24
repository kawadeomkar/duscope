### Added

- Every release archive, `.deb` package and Homebrew install now carries `THIRD-PARTY-NOTICES`: the licence texts of the third-party crates the duscope binary is built from, and of the C code of musl libc and the mimalloc allocator that the Linux builds hold. The `.deb` installs it as `/usr/share/doc/duscope/THIRD-PARTY-NOTICES`, which its copyright file now points to; the archives hold it beside `README.md`, and Homebrew keeps it in the formula's prefix.
