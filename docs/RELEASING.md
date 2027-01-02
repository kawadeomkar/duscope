# Releasing duscope

This is the checklist every `v*` tag follows, step by step, from plan/SPEC.md "Versioning,
branching and releases" (P1-REL-01). A release is a signed tag on a commit of `main`, or, for
a patch `main` cannot carry, of its hotfix branch
([From a hotfix branch](#from-a-hotfix-branch)); pushing it runs
[release.yml](../.github/workflows/release.yml), which builds, attests, hosts and publishes
everything. Nothing is published by hand.

Tags `v0.1.0` to `v0.4.0` close phases 1 to 4 and `v1.0.0` the phase-5 gate. Between gates a
patch release (`v0.2.1`) carries fixes, never features ([Patch releases](#patch-releases) says
which entries it may hold), and a pre-release (`v1.0.0-rc.1`) may come before a release
([Pre-releases](#pre-releases)).

## Release checklist

1. **`main` is green and measured.** The last CI run on `main` passed on all three runners, and
   the latest nightly harness result on the `bench-results` branch is at most 72 hours old and
   within the phase's gate: bench-linux's, while bench-macos is paused
   ([runners.md](runners.md#paused)). The scheduled CI run (daily at 09:41 UTC) ran on the
   release commit and passed its `macos-26` legs: `checks`, `platform`, `pixels`,
   `mcp-conformance` and `size (macos-26)`, which no other event runs. A tag waits for the
   schedule to reach its commit. The schedule runs `main`'s head alone, so nothing merges onto
   `main` between the release commit and that run: a release commit that `main` has moved past
   never gets those legs, and the release is tagged on another release commit, made on the
   newer head. A leg cancelled with no runner acquired is run again
   (`gh run rerun <id> --failed`), and a leg that fails holds the tag. The latest
   nightly-fuzz.yml run passed its stress legs, `stress (ubuntu-24.04)` and
   `stress (macos-26)`, which run the race loops of `just stress`: a failing loop files no
   issue, so `verify-tag` cannot see it, and a red leg holds the tag until the failure is
   fixed, or handled in private as a vulnerability
   ([SECURITY.md](../SECURITY.md#reporting-a-vulnerability)). No issue labelled `fuzz` is
   open: nightly-fuzz.yml files
   one for each target that fails, and `verify-tag` refuses every tag while one is, a patch's
   and a pre-release's too. Close it once its failure is fixed, or once the failure is handled
   in private as a vulnerability ([SECURITY.md](../SECURITY.md#reporting-a-vulnerability)).
   The label is how `verify-tag` finds those issues, so it also refuses every tag while the
   label `fuzz` is missing (a renamed or deleted label would hide the issues it held), and
   whenever it cannot read GitHub's answer. Never rename or delete the label; rename it back
   if it was renamed. nightly-fuzz.yml makes it when it first files an issue. Before then, or
   after a deletion, make it with the last command below, and label `fuzz` again each open
   issue titled `nightly-fuzz: the <target> target fails`.

   ```sh
   gh run list --workflow ci.yml --branch main --limit 1
   gh run list --workflow ci.yml --branch main --event schedule --limit 1   # on the release commit
   gh run list --workflow nightly-fuzz.yml --limit 1                        # its stress legs
   gh run list --workflow nightly-bench.yml --branch main --limit 3
   gh issue list --label fuzz --state open
   gh label list --search fuzz            # the label `fuzz` is there
   gh label create fuzz --color B60205    # only when it is not
   ```

2. **The release commit.** On a branch `rel-vX.Y.Z` from `main`, assemble the changelog and bump
   every crate's version in one commit, then merge it through a pull request as usual. The pull
   request adds no fragment (it assembles them), so it carries the `no-changelog` label, which
   the required `changelog` check accepts.

   A release that first writes a new `index_version` names itself in the same commit. When
   `INDEX_VERSION` differs from the previous release's, add "Written from vX.Y.Z." as the
   first line of that version's entry in the Changelog of
   [index-format.md](index-format.md#changelog), as the 2.1 entry has, and name the release
   beside the version in its `scan_meta` table's `index_version` row, before the commit below.
   The spec's compatibility row takes the same release with step 7's spec edits. The two lines
   compare the constant wherever it is defined in the crate:

   ```sh
   git grep -h 'const INDEX_VERSION' vPREVIOUS -- crates/duscope-core/src
   git grep -h 'const INDEX_VERSION' -- crates/duscope-core/src
   ```

   The first release commit of 1.0.0 (its first pre-release's, when one comes first) also
   moves the envelope's `schema_version` to "1.0", which no release before it moves: it sets
   `SCHEMA_VERSION` (crates/duscope-core/src/envelope.rs) to "1.0", updates the goldens and
   tests that print the version, and copies each file of `schemas/envelope/` into
   `schemas/envelope/history/1.0/`, which the tests ask for once the version is 1.0
   ([schemas/README.md](../schemas/README.md)).

   Then assemble the changelog, bump the versions and commit:

   ```sh
   scripts/changelog.py assemble X.Y.Z          # dates the section, deletes the fragments
   # set version = "X.Y.Z" in [workspace.package] and version = "=X.Y.Z" in the
   # workspace crates' entries of [workspace.dependencies] (Cargo.toml), and the
   # two versions in server.json, then:
   cargo update --workspace
   cargo update --workspace --manifest-path fuzz/Cargo.toml   # fuzz/ is a workspace of its own
   git commit -am "REL: vX.Y.Z"
   ```

   `fuzz/Cargo.lock` names the workspace crates too, at their versions; without the second
   update it keeps the previous release's, which `cargo fuzz` rewrites on every run. The binary
   takes its library crates at `=X.Y.Z`, never a range: they promise no API at any version, so
   `cargo install duscope` builds with the libraries released beside it, `--locked` or not.

   `X.Y.Z` is the tag's version: `X.Y.Z-rc.N` for a pre-release
   ([Pre-releases](#pre-releases)). For a patch, `assemble` warns when the section would hold
   an entry a patch may not ([Patch releases](#patch-releases)), whose tag `verify-tag` then
   refuses: that change waits for the next minor, and the patch ships without it, from a
   hotfix branch ([From a hotfix branch](#from-a-hotfix-branch)).

3. **Within budget.** On the release commit:

   ```sh
   just size                  # stripped binary against size_budget in the justfile
   just repro                 # twice, on two checkouts: the same SHA-256
   just deny advisories       # and `just deny` for licences, bans and sources
   just repro-dist aarch64-apple-darwin        # the build release.yml makes for that target
   cargo test -p duscope --test dependencies   # DEPENDENCIES.md against cargo metadata
   ```

   release.yml builds each target's archive with the `dist` profile, as `just repro-dist <target>`
   does for any target in [dist-workspace.toml](../dist-workspace.toml): on an Apple-silicon Mac,
   `aarch64-apple-darwin`; a musl target needs what step 4 installs. Its `cargo auditable` is
   clean when its build succeeds: it embeds the Cargo.lock dependency list that
   `just deny advisories` has just checked against the advisory database, as release.yml's
   builds do. The recipe warns when cargo would run cargo-auditable from another path than
   release.yml's (step 4); the build still checks the list, though its binary will not equal
   the archive's. The `dependencies` test fails when `DEPENDENCIES.md`'s tables and
   the direct dependencies of the published crates differ (a `cargo tree` count does not
   match the table, which covers all six published crates). The CI jobs `size`, `repro` and
   `build-time` (against the ceiling `BUILD_TIME_BUDGET_SECS` in `ci.yml`) on that
   commit must be green too.

   The kernel floor runs on the release commit as well. duscope supports Linux 5.10 and later
   ([limits.md](limits.md#linux-510-and-later)); CI's runners have newer kernels, where the
   tests answer as the older ones only by emulation. From a Linux machine with the musl target
   (`just setup`), run the tests on a machine whose kernel is 5.10: a VM booted from Debian
   11's cloud image, on its own kernel rather than a backport's, that `ssh HOST` reaches
   without a password and where `sudo` asks for none. Debian 11's security suite has moved to
   the archive: in its `/etc/apt/sources.list`, take `bullseye-security` from
   `http://archive.debian.org/debian-security` (and the other suites from
   `http://archive.debian.org/debian` once they move there too) before `apt-get update`. Then
   install the tools CI's `platform` job installs but hfsprogs, which Debian 11 does not have
   (the HFS+ test is skipped, so HFS+ is not tested at the floor), and without exfat-fuse, so
   that exFAT mounts with the kernel's driver. The mkfs tools go to `/usr/sbin`, which root's
   `PATH` holds and the user's does not; the script looks for them as root:

   ```sh
   sudo apt-get install -y exfatprogs dosfstools btrfs-progs xfsprogs ntfs-3g squashfs-tools \
     f2fs-tools genisoimage erofs-utils   # on HOST
   scripts/kernel-floor.sh HOST   # here: duscope-walk's tests as the user, the platform tests as root
   ```

   The script fetches nothing: it builds offline, copies the test binaries and the files they
   read to HOST, runs duscope-walk's tests there as the user and the `platform-tests` list as
   root, as CI runs them, removes what it copied, and prints a summary. Paste the summary, from
   its kernel line to `PASS`, into the release commit's pull request (step 2). A `FAIL` is
   fixed before the tag. The summary names the commit with its subject and tree, each
   filesystem the kernel has no driver for, whose parts of the platform tests skip, as they do
   in CI, and the two tests skipped by name, each with why. The symbol test is left out of the
   list the script runs: it reads the imports of a dynamically linked binary, which the static
   musl build has none of, and CI's `platform` job runs it on the glibc build. The HFS+ test is
   skipped where HOST lacks `mkfs.hfsplus`. Any other tool missing on HOST fails its test, and
   a test the script names that the justfile's list no longer holds stops the run. The
   filesystem modules the run loaded stay loaded on HOST.

4. **Tag and watch.** Sign the tag on the release commit, the `REL: vX.Y.Z` squash on `main`,
   with the key in [.github/allowed_signers](../.github/allowed_signers) and push it.
   `verify-tag` refuses a tag on any other commit: the subject must be `REL: vX.Y.Z`, with the
   pull request's number or without it, which a pull request merged later does not have, and the
   commit must be on `main`, where a squash merge puts none of the release pull request's own
   commits. Name the commit by its SHA all the same, never by `main`'s tip, which a later merge
   moves: a refused tag is already pushed, and has to be deleted and made again:

   ```sh
   git fetch origin main
   rel=$(git log origin/main -1 --format=%H --grep='^REL: vX\.Y\.Z (#')   # the release commit
   git show -s --format='%h %s' "$rel"       # REL: vX.Y.Z (#N)
   git tag -s vX.Y.Z -m "duscope X.Y.Z" "$rel"
   git push origin vX.Y.Z
   # The tag's run: release.yml also runs on every pull request.
   gh run watch "$(gh run list --workflow release.yml --event push --branch vX.Y.Z --limit 1 \
     --json databaseId --jq '.[0].databaseId')"
   ```

   A tag `verify-tag` refused has published nothing; move it to the release commit rather than
   leave it. Delete it on GitHub, then locally (`git push origin :refs/tags/vX.Y.Z`, then
   `git tag -d vX.Y.Z`; the tag ruleset lets the owner through and says "Bypassed rule
   violations"), check that both are gone, and tag again as above.

   Watch `verify-tag`, the builds, the `.deb` jobs and their install tests, `host` and
   `publish-crates` to the end. `publish-crates` waits for your approval in the `release`
   environment: approve it (the run's page, "Review deployments") once `host` has published the
   GitHub Release. Then check the attestations:

   ```sh
   gh release download vX.Y.Z --dir /tmp/duscope-vX.Y.Z
   for f in /tmp/duscope-vX.Y.Z/duscope-*.tar.xz /tmp/duscope-vX.Y.Z/*.deb \
     /tmp/duscope-vX.Y.Z/duscope-installer.sh /tmp/duscope-vX.Y.Z/sha256.sum; do
     gh attestation verify "$f" --repo kawadeomkar/duscope \
       --signer-workflow kawadeomkar/duscope/.github/workflows/release.yml --source-ref refs/tags/vX.Y.Z
   done
   (cd /tmp/duscope-vX.Y.Z && sha256sum -c sha256.sum)
   ```

   Each binary archive, each `.deb`, the shell installer and `sha256.sum` carry an attestation
   made by `release.yml` at the tag (v0.4.x and earlier: the archives and `.deb`s alone), and
   `sha256.sum` lists the archives, `source.tar.gz` and the `.deb`s.
   `source.tar.gz`, cargo-dist's source archive, carries none, so the loop leaves it out.
   `--repo` alone would accept an attestation made by any workflow run of the repository, a
   pull request's included; `--signer-workflow` and `--source-ref` accept only this file's, at
   this tag.

   Then check that each archive holds the binary its source builds (DEV-188). On the runner
   image the tag's `build-local-artifacts` job used for the target (the target's runner in
   [dist-workspace.toml](../dist-workspace.toml), at the image version its log names under
   "Runner Image"), check the tag out twice, at two paths, and run `just repro-dist <target>`
   in each, with the target installed (`rustup target add`) and, for a musl target,
   `musl-tools`, as the job installs them, and with `cargo-auditable` where the job ran it from
   (the log's "cargo-auditable installed at" line). From v0.4.0 that is `/opt/duscope-build/bin/`
   on every runner, the justfile's `cargo_auditable_dir` and release.yml's `CARGO_AUDITABLE_DIR`:
   `just auditable-path` copies the cargo-auditable `just setup` installed there (with `sudo` the
   first time) and takes it out of `$CARGO_HOME/bin`, which cargo searches first when `PATH`
   does not name it; put the directory on `PATH` ahead of any other copy, and
   `just auditable-path check` says whether cargo runs it from there. Up to v0.3.0 it was where `taiki-e/install-action` put it:
   `/home/runner/.cargo/bin/` on Ubuntu and `/Users/runner/.install-action/bin/` on macOS.
   cargo-auditable makes itself the workspace crates' `RUSTC_WORKSPACE_WRAPPER` by its own path,
   and cargo hashes the wrapper's path into their `-C metadata`: v0.3.0's musl archive rebuilds
   exactly through `/home/runner/.cargo/bin/cargo-auditable`, and differs through a copy at
   `/root/.cargo/bin/` or `/opt/tools/`. The two checkouts share one copy, so they cannot show
   it. The two builds print one SHA-256, and the archive's binary has it too:

   ```sh
   just repro-dist aarch64-apple-darwin      # in each checkout of the tag: the same SHA-256
   tar -xJOf /tmp/duscope-vX.Y.Z/duscope-aarch64-apple-darwin.tar.xz \
     duscope-aarch64-apple-darwin/duscope | shasum -a 256     # and the archive's binary
   ```

   The recipe runs what cargo-dist runs, under the same environment; the toolchain is
   `rust-toolchain.toml`'s anywhere, but the linker and SDK are the image's, so a build on
   another machine may differ. v0.2.0 cannot be rebuilt this way (Rust 1.88, another linker):
   the first tag checked is the next one.

   crates.io takes five new crates at once and about one every ten minutes after that, so a
   release that adds crates may need `publish-crates` re-run after the wait (DEV-12).

5. **Homebrew.** `release.yml` opens a pull request in `kawadeomkar/homebrew-tap` with the
   `HOMEBREW_GITHUB_API_TOKEN` secret ([Secrets](#secrets); the tap has no `autobump.yml`, so
   the two never race): the version bump, or, for the first release, when the tap has no
   formula yet, the formula itself, copied from `packaging/homebrew/duscope.rb` with the tag's
   source archive and its checksum. First compare the tap's formula with this repository's, as
   shown below. Let the tap's `tests.yml` build the bottles on the pull request (it also audits
   the formula and runs its test), then run the tap's `publish.yml` on the pull request,
   which merges it with the bottle block. Never merge it with GitHub's button: the
   formula then keeps the previous release's bottle block, whose bottles unpack to the old
   version, and `brew install` fails with "Unexpected bottle contents" (v0.2.0's, repaired by
   a tap pull request that dropped the stale block and landed through `publish.yml`,
   kawadeomkar/homebrew-tap#4). A re-run of the release opens no second
   pull request: the job stops when the formula is already at the tag or its pull request is
   open.

   The bump changes the formula's URL and checksum alone. Any other change is made in
   `packaging/homebrew/duscope.rb` and carried to the tap by hand, on the version-bump pull
   request: merged before it, a line could name a file the previous release's source does not
   hold, and merged after it, the bottles are already built without the line. Compare the two
   files from a checkout of the tag, in bash or zsh:

   ```sh
   brew tap kawadeomkar/tap && brew update
   f() { sed -e '/^  url /d' -e '/^  sha256 /d' -e '/^  bottle do$/,/^  end$/d' "$1"; }
   diff -B <(f packaging/homebrew/duscope.rb) <(f "$(brew --repository kawadeomkar/tap)/Formula/duscope.rb")
   ```

   It prints nothing when only the URL, the checksum and the bottles differ. Make each change it
   prints in the formula on the pull request's branch, `bump-duscope-X.Y.Z`, and push it there.
   Then wait for `tests.yml` to build the bottles again from the pushed commit, and run
   `publish.yml` only once the run on the pull request's head commit is green: an earlier run's
   bottles were built from the formula without the change.

6. **apt.** From phase 5, when the apt repository opens, `apt.yml` follows the
   tag's run of release.yml once it succeeds ([apt.md](apt.md#how-the-repository-is-built)):
   it checks the key, rebuilds the repository with `reprepro` from the GitHub
   Releases (`stable` the newest release, `testing` the newest release or
   pre-release), checks each `.deb` against its attestation, signs with the
   subkey (it fails when the subkey expires within 60 days), installs duscope
   from the result in Debian 12 and Ubuntu 22.04 containers on both
   architectures, publishes it to GitHub Pages and installs from the live
   repository again, with [apt.md](apt.md#installing)'s commands. Watch it to
   the end; its `live-install` jobs are the check in a clean container:

   ```sh
   gh run watch "$(gh run list --workflow apt.yml --event workflow_run --limit 20 \
     --json databaseId,conclusion --jq 'map(select(.conclusion != "skipped"))[0].databaseId')"
   ```

   Every run of release.yml starts one of apt.yml, and each lists `main` as its branch, so the
   newest is not always the tag's: those a pull request's run starts are skipped, and the
   newest one not skipped is the tag's. A release whose run needed a re-run starts it again
   when the re-run succeeds. To publish for a tag by hand, after a fix or a pulled release:
   `gh workflow run apt.yml -f tag=vX.Y.Z`. Until the key ceremony (P5-SEC-02), a release's
   run and a dispatched one fail at their first step, which says so; the release itself is
   unaffected.

7. **After the release.** On a clean machine, `cargo install duscope --locked` and
   `brew install kawadeomkar/tap/duscope`. Commit the release's spec edits in `plan/` (DEV-6),
   and update the Tracker's phase row and current-state line, and the proposal's decision log
   when a gate decision was taken.

8. **Yearly.** Before each secret in the table below expires, rotate it and record the new
   dates there: a token that lives 12 months a month before its anniversary, so that no
   release meets it expired, and the apt signing subkey about ten months after it is made,
   before `apt.yml`'s 60 days ([apt.md](apt.md#rotating-the-signing-subkey)).

### Patch releases

A patch release (`vX.Y.Z` with Z > 0) carries fixes, never features: its section of
`CHANGELOG.md` holds `Changed`, `Fixed` and `Security` entries alone. `Changed` is there for
what a fix changes, such as an input now refused or a narrower permission; a new flag, field or
verb is `Added` and waits for the next minor, as does a `Deprecated` or `Removed` entry.
`verify-tag` refuses a patch's tag whose section holds any other, and
`scripts/changelog.py assemble` warns when the section it makes would (step 2).

A patch release follows steps 2 to 7, step 5 only when it is the newest release (the
`homebrew` job bumps the tap's formula then, and not for a patch of an older minor). In place
of step 1, the latest nightly result on `main` is at most 72 hours old, and no issue labelled
`fuzz` is open; the gate is not re-judged.

A security release may be tagged without a nightly result of the last 72 hours when no bench
runner reports (the nightly skips every platform:
[runners.md](runners.md#when-a-runner-is-offline)), and its release notes say so in one
sentence. Minor releases, and the other patch releases, keep the rule. The sentence is the
note of the version's section: before the assemble, add the section undated above the newest
one in `CHANGELOG.md` with the sentence under it, and `scripts/changelog.py assemble` dates the
heading and keeps the sentence above the assembled sections, which the GitHub Release takes as
its notes:

```markdown
## [X.Y.Z] - Unreleased

No nightly benchmark result of the last 72 hours stands behind this release: no benchmark runner was reporting.
```

#### From a hotfix branch

A patch is tagged on `main` when `main` can be released as it stands. When it cannot, because
it holds work since the minor's tag that a patch must not carry (a fragment waits in
`changelog.d` other than the patch's own), the patch ships from
`hotfix/vX.Y.Z`, a branch from the tag of the minor's latest release (`vX.Y.0`, or its
latest patch). `verify-tag` accepts a tag whose commit is on `main` or on the hotfix branch of
the tag's own name, and only a patch's: a `vX.Y.0` or a pre-release on a hotfix branch, and a
tag on any other branch, release nothing. The branch holds the fix, the backports of other
fixes, the version bump and the assembled changelog; nothing else ships. In order:

1. **The branch.** Make it from the tag and push it:

   ```sh
   git switch -c hotfix/vX.Y.Z vX.Y.W        # the minor's latest release
   git push origin hotfix/vX.Y.Z
   ```

   A tag runs the `release.yml` of the commit it tags. On a branch from a tag made before
   `verify-tag` accepted hotfix branches, that copy refuses the tag, so the branch first takes
   the change itself: a cherry-pick of the commit on `main` that made it
   (`git log --oneline origin/main -- .github/workflows/release.yml` lists it), with any later
   fix of `release.yml` the release needs.
2. **The fix and the backports.** Each is a `git cherry-pick -x` of its commit on `main`, with
   its fragment cut to the lines it ships, of the sections a patch holds
   ([Patch releases](#patch-releases)), in a pull request into
   `hotfix/vX.Y.Z` labelled `full-ci`, which runs `main`'s full set of checks. No branch
   protection holds a hotfix branch
   ([github-settings.md](github-settings.md#owned-by-other-packages)), so merge each only once
   its checks pass. For the same reason `verify-tag`'s check that a patch's tag is on its hotfix
   branch proves only that someone pushed the commit there: the signed tag is the only gate, so
   sign only a commit whose checks you have seen pass.
3. **The release commit.** Steps 2 and 3, on a branch `rel-vX.Y.Z` from `hotfix/vX.Y.Z` and
   through a pull request into it, labelled `full-ci` as well as `no-changelog`.
4. **The tag.** Step 4 on the branch, at the release commit. `verify-tag` reads the signers
   from `main`'s `.github/allowed_signers`, as for every tag. Keep the branch afterwards: a
   re-run of the whole release verifies the tag again.

   ```sh
   git fetch origin hotfix/vX.Y.Z
   rel=$(git log origin/hotfix/vX.Y.Z -1 --format=%H --grep='^REL: vX\.Y\.Z (#')
   git show -s --format='%h %s' "$rel"       # REL: vX.Y.Z (#N)
   git tag -s vX.Y.Z -m "duscope X.Y.Z" "$rel"
   git push origin vX.Y.Z
   ```

   The GitHub Release is marked latest, and the tap's formula bumped, only when no published
   GitHub Release names a higher version, so a patch of an older minor leaves both at the
   newer one. `verify-tag` counts the releases that are published and not pre-releases, not
   the tags: a tag that released nothing, a draft, and a pulled release (marked a pre-release:
   [Pulling a release](#pulling-a-release)) do not hold the patch back.
5. **Back on `main`.** After the release, a pull request on `main`, `REL: vX.Y.Z on main` with
   the `no-changelog` label, adds the version's section to `CHANGELOG.md` and removes the
   fragments whose entries the release shipped, so the next minor does not list them again.
   `CHANGELOG.md` changes only at a release, so while `main` has made none since the branch's
   tag, the tag's file is `main`'s with the new section; otherwise copy the section in by
   hand, in version order. The release commit deleted the fragments it assembled: remove each
   from `main`, or, where `main`'s copy holds more than the release shipped, those lines alone.

   ```sh
   git switch -c rel-vX.Y.Z-main origin/main
   git restore --source vX.Y.Z CHANGELOG.md
   git diff --numstat CHANGELOG.md          # lines added, none removed
   git diff --name-only --diff-filter=D vX.Y.Z^ vX.Y.Z -- changelog.d   # the shipped fragments
   # remove those fragments, or cut them, then
   git commit -am "REL: vX.Y.Z on main"
   ```

### Pre-releases

A pre-release (`vX.Y.Z-rc.N`, or another pre-release suffix `verify-tag` accepts) follows the
release checklist from `main`, never from a hotfix branch. Step 2 runs
`scripts/changelog.py assemble X.Y.Z-rc.N`, which assembles the fragments merged since the
release or pre-release before it into the pre-release's section and deletes them, as for a
release. The release `X.Y.Z` assembles as usual: `assemble X.Y.Z` takes in the entries of every
`X.Y.Z-*` section, oldest first and ahead of the fragments merged after the last pre-release,
and its section replaces theirs, so its notes list every change since the release before it.
It needs no fragment of its own when nothing merged after the last pre-release. A
pre-release's notes, the sentences above its first `###` heading, go with its section. The
release's own notes go in its undated section, as [Patch releases](#patch-releases) shows,
added after the last pre-release is assembled and just before `assemble X.Y.Z`: while an
undated section waits, `assemble` refuses every other version.

A pre-release is never GitHub's latest and never bumps the tap's formula (step 5). Its crates
publish as pre-release versions, which `cargo install duscope` passes over unless asked for
by `--version`, and the apt repository's `testing` suite holds it while `stable` keeps the
release before ([apt.md](apt.md#the-testing-suite)).

### Security releases

A vulnerability reported through [SECURITY.md](../SECURITY.md) is fixed in private, then ships
as a patch release of the latest minor, the only one supported before 1.0. In order:

1. **The advisory.** Accept the private report: it becomes the draft GitHub security advisory
   (GHSA). Set the affected versions (`< X.Y.Z`, the coming patch release) and the severity
   there, and keep the discussion in it.
2. **The CVE.** Whether the advisory gets one is decided as
   [SECURITY.md](../SECURITY.md#security-releases) says (step 2 there). Where it does, request
   it from the advisory page ("Request CVE"); GitHub assigns it, usually within a few days, and
   it shows on the advisory. Otherwise the advisory stands alone, and is published all the same.
3. **The fix.** Open the advisory's temporary private fork ("Start a temporary private fork"),
   and invite the reporter to it when they want to review. The fix, its tests and a fragment
   `changelog.d/GHSA-xxxx-xxxx-xxxx.md` go there, on a branch from `main`. The fragment's
   `### Security` section holds a line for each vulnerability the fix closes, naming its
   advisory, and its CVE where it has one; `### Changed` and `### Fixed`, the other sections a
   patch may hold ([Patch releases](#patch-releases)), say what else the fix changes. CI does
   not run in the private fork, so run `just check-full` on both platforms before merging.
   Then merge the fix from the advisory page into `main`.
4. **The release.** Follow [Patch releases](#patch-releases) at once, without a recent nightly
   result if no bench runner reports, as it says. The release ships from `main` only when the
   fix's fragment is the only one waiting there: `main` then holds no user-visible change since
   the latest release but the fix, and `scripts/changelog.py assemble` makes a section of the
   fix's lines. When any other fragment waits, `main` holds work a patch must not carry and
   its notes would not list, since a tag on `main` ships whatever `main` holds, so the release
   ships from `hotfix/vX.Y.Z` ([From a hotfix branch](#from-a-hotfix-branch)): the fix, once
   merged into `main`, is cherry-picked onto the branch with its fragment, beside any
   backported fixes, and the section lists what the branch ships; the pull request back on `main`
   removes the fix's fragment with the others the release shipped. No fragment is moved aside
   for an assemble, on `main` or on the branch: the notes of a release list what its binary
   carries.
5. **Disclosure.** Publish the advisory once the release's assets and crates are live, and no
   later than 90 days after the report. Publishing it adds it, with its CVE if it has one, to
   the GitHub Advisory Database, from which Dependabot alerts the crates' dependents.
6. **RUSTSEC**, from 1.0 on. When an affected library crate (`duscope-core`, `duscope-walk`,
   `duscope-treemap`, `duscope-tui` or `duscope-mcp`) is to have one, as
   [SECURITY.md](../SECURITY.md#security-releases) says (step 5 there), open a pull request in
   [rustsec/advisory-db](https://github.com/rustsec/advisory-db) that adds
   `crates/<crate>/RUSTSEC-0000-0000.md` (the database assigns the number), with the crate,
   the date, the advisory's URL, the GHSA id, and the CVE id where there is one, as
   `aliases`, and the fixed version under `patched`. `cargo audit` and `cargo deny` then
   report the vulnerable versions to the crate's dependents.
7. **The affected versions.** A version too dangerous to leave installable is pulled as
   [Pulling a release](#pulling-a-release) says. Otherwise it stays, and the advisory names
   the fix.

## Secrets

Every secret the release and benchmark pipelines read, and the one key outside GitHub. A secret
a release step reads lives in a GitHub environment that its job names, which hands it to that
job alone, and only on the refs the environment's deployment policy allows
([github-settings.md](github-settings.md#environments)); a repository secret reaches every
workflow run of every branch and pull request of the repository. `BENCH_RUNNERS_TOKEN`
(Administration read) and the vendor keys (budget-capped) are repository secrets.

| Name | Where used | Scope | Where set | Created | Expires | Rotation owner |
| --- | --- | --- | --- | --- | --- | --- |
| crates.io trusted publishing | `release.yml`, `publish-crates`: `rust-lang/crates-io-auth-action` trades the job's OIDC token for a crates.io token that lives 30 minutes | the six `duscope*` crates, publishing from `kawadeomkar/duscope`'s `release.yml` in the `release` environment only | crates.io, each crate's Settings → Trusted Publishing; the `release` environment, which deploys from `v*` tags alone after the author's approval | at the v0.1.0 release; the environment before the first tag whose `release.yml` names it | never (no standing secret) | author |
| `CARGO_REGISTRY_TOKEN` | none from v0.1.0; v0.0.1 published with it | `publish-update` on `duscope*` (DEV-12) | repository secret, still set after v0.4.0 | 2026-10-25 | to be revoked on crates.io and the secret deleted, as was due after v0.1.0 ([github-settings.md](github-settings.md#environments)) | author |
| `HOMEBREW_GITHUB_API_TOKEN` | `release.yml`, the `homebrew` job's one step that opens the tap's pull request: the version bump, or the first release's formula | fine-grained: contents and pull requests (write) on `kawadeomkar/homebrew-tap` only | the `tap` environment, which deploys from `v*` tags alone | at the v0.1.0 release | 12 months after creation | author |
| `BENCH_RUNNERS_TOKEN` | `nightly-bench.yml`, the probe that lists the runners (DEV-4) | fine-grained: Administration (read) on `kawadeomkar/duscope`, nothing else | repository secret | 2026-10-25 | 12 months after creation | author |
| `APT_SIGNING_SUBKEY` and `APT_SIGNING_PASSPHRASE` | `apt.yml`, the `build` job alone (from phase 5): the subkey its import step, the passphrase its signing step | the signing subkey of the apt key, exported alone under its own passphrase; the primary key stays offline on a hardware token (P5-SEC-02, DEV-140) | the `apt` environment, which deploys from `main` alone | at P5-SEC-02 | 12 months after creation; `apt.yml` fails 60 days before; rotated as [apt.md](apt.md#rotating-the-signing-subkey) says | author |
| `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY` | the MCP smoke scripts, run by a dispatch of `ci.yml` (`mcp-smoke`); the eval runs on the author's machine with the author's own Claude Code login, not these | each vendor's key with a monthly budget cap | repository secrets | before 1.0 (the Gate 5 checklist); not set before | 12 months after creation | author |
| Tag-signing key | `git tag -s`; `verify-tag` checks the public half in `.github/allowed_signers` | the author's SSH signing key | the author's machine | before v0.0.1 | at the author's discretion; a new key is a pull request to `allowed_signers` | author |

**The tap token.** `HOMEBREW_GITHUB_API_TOKEN` is used only at the end of a release, when the
`homebrew` job pushes the tap's branch, so a token without write access fails there with a 403
("Permission to kawadeomkar/homebrew-tap.git denied"). Create it on GitHub's fine-grained token
page (`github.com/settings/personal-access-tokens/new`) with repository access "Only select
repositories" set to `kawadeomkar/homebrew-tap` and the repository permissions Contents and
Pull requests set to "Read and write" (Contents "Read-only" is the 403). GitHub shows the value
once: while it is on screen, check that it can push, then store it in the `tap` environment
with `gh secret set HOMEBREW_GITHUB_API_TOKEN --env tap --repo kawadeomkar/duscope`:

```sh
read -rs T   # paste the token
sha=$(gh api repos/kawadeomkar/homebrew-tap/commits/main --jq .sha)
GH_TOKEN=$T gh api -X POST repos/kawadeomkar/homebrew-tap/git/refs -f ref=refs/heads/token-check -f sha="$sha" --jq .ref &&
  GH_TOKEN=$T gh api -X DELETE repos/kawadeomkar/homebrew-tap/git/refs/heads/token-check &&
  echo "the token can push to the tap"
unset T
```

A failed `homebrew` job is re-run alone once the secret holds a working token
(`gh run rerun <run> --failed`); it opens no second pull request. A re-run runs the tag's copy
of the job, so a fault in the job's own script is fixed on `main` for the next release, and
the pull request is opened by hand with the script's commands, as v0.2.0's was.

**Trusted publishing (DEV-22).** From v0.1.0 crates.io publishes through trusted publishing,
not the long-lived `CARGO_REGISTRY_TOKEN`: no standing secret can be stolen and used to
publish, and a crate published from anywhere but `release.yml` on this repository is refused.
crates.io allows it only for a crate that already exists, which all six do since v0.0.1. Before
the v0.1.0 tag the author adds, on crates.io, a trusted publisher to each of the six crates
(repository `kawadeomkar/duscope`, workflow `release.yml`); after v0.1.0 has published, the
author revokes the token on crates.io and deletes the secret (still to do after v0.4.0:
[github-settings.md](github-settings.md#environments)).

A publisher that names no environment accepts any run of a file named `release.yml` in the
repository, on any branch: whoever can push a changed one can publish. So `publish-crates`
names the `release` environment, which deploys from `v*` tags alone and waits for the author's
approval, and each crate's one trusted publisher names `release` too
([github-settings.md](github-settings.md#environments): replace the publisher, never add a
second, since one without an environment stays valid beside it).

The limit: the environment stops a run of another ref and a run nobody approved, not a
credential that administers the repository. Such a credential can change the environment's
deployment policy and its approval rule, or approve its own deployment; the author's `gh`
login, and any tool that acts with it, holds one. So the gate holds only while the author
alone administers the repository and the tag-signing key cannot sign without the author (a
passphrase or a touch at each use). It is revisited before anyone else gets push rights, and
at 1.0.

## Pulling a release

When a release must be withdrawn, in this order:

1. Yank the crate versions, newest dependent first:

   ```sh
   for crate in duscope duscope-mcp duscope-tui duscope-treemap duscope-core duscope-walk; do
     cargo yank --version X.Y.Z "$crate"
   done
   ```

2. Mark the GitHub Release as a pre-release and delete its assets, so the shell installer's
   "latest" skips it:

   ```sh
   gh release edit vX.Y.Z --prerelease
   gh release view vX.Y.Z --json assets --jq '.assets[].name' |
     xargs -n1 gh release delete-asset vX.Y.Z --yes
   ```

3. Open a pull request in `kawadeomkar/homebrew-tap` that reverts the formula and its bottle
   block to the previous release.
4. Remove the version from the apt repository and publish the previous `.deb` again (from
   phase 5). `apt.yml` rebuilds the repository from the releases that still have their
   `.deb`s, so once step 2 has deleted the assets, run it for the previous release, which
   `stable` then holds again: `gh workflow run apt.yml -f tag=vX.Y.W`.
5. Say so in the next release's notes, in one sentence: before its assemble, add its section
   undated with the sentence under it, as [Patch releases](#patch-releases) shows for the
   nightly's (`X.Y.Z was pulled: ...`). It is a note, not an entry: a `Removed` line would
   make a patch's tag fail `verify-tag`, and the pulled version's own section stays as it was
   released.

The version number is burned: the fix ships as the next patch release. A released tag is never
deleted; only a tag `verify-tag` refused, which published nothing, is moved (the release
checklist's [step 4](#release-checklist)). The pulled release, now a pre-release, no longer
counts as the newest: the next patch of an older minor can be latest again.
