### Added

- The shell installer and `sha256.sum` of each release carry a build attestation, as the archives and the `.deb` packages do, and `sha256.sum` lists the two `.deb` packages.

### Changed

- The command that checks a downloaded file's attestation, in the README and in each release's notes, names the release workflow and the release's tag (`--signer-workflow kawadeomkar/duscope/.github/workflows/release.yml --source-ref refs/tags/vX.Y.Z`). With `--repo` alone it accepted an attestation made by any workflow run of the repository, a pull request's included.
- The apt repository's install commands (docs/apt.md) check the key they download before apt trusts it: unless the file holds one key, public or secret, with the fingerprint docs/apt.md records, they remove it and stop. They install that key as gpg exports it from a keyring of its own, not the downloaded file, and write the sources file themselves rather than download it, since a sources file from the site could name a key of its own or trust the repository with no key.
- crates.io publishing runs in a `release` environment, for `v*` tags alone, that waits for the maintainer's approval.
