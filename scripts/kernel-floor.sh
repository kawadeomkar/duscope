#!/usr/bin/env bash
# The Linux kernel floor, run. duscope supports Linux 5.10 and later (docs/limits.md, "Linux 5.10
# and later"); CI runs every change on a newer kernel, where the scanner's tests answer as the
# older ones only by emulation. This builds the tests of the commit checked out for musl, as the
# release binaries are built, copies them to a machine running the floor's kernel, and runs
# them there as CI runs them: duscope-walk's tests whole, a debug build, as the ssh user (the
# crate that makes the scan's and clean's system calls), then as root the Linux platform tests
# of the justfile's platform-tests list, which mount filesystems, a release build with the
# duscope binary beside them, as `just platform-tests` runs them, but two left out by name: the
# symbol test, which reads the imports of a dynamically linked binary (CI's platform job runs it
# on the glibc build; this static musl build imports nothing, and the test refuses such a binary
# rather than pass it), and the HFS+ test where HOST has no mkfs.hfsplus (hfsprogs, which Debian
# 11 does not have). Any other test that would skip for a missing tool fails, as in CI. A
# filesystem the kernel has no driver for is probed as CI's platform job probes it, and the
# parts of the tests that mount it skip. The commit's files go along, at the path they were
# built from, for the tests that read them. Run before each release (docs/RELEASING.md, step 3).
#
#   scripts/kernel-floor.sh [--keep] HOST    build here, run on HOST over ssh: a machine booted
#                                            from Debian 11's cloud image, on its own kernel, 5.10
#   scripts/kernel-floor.sh [--keep] --here  build and run here, on this machine's kernel
#
# Here: Linux, with the musl target and musl-tools (`just setup`), jq, and the crates already
# fetched: the build is offline (`cargo fetch --locked` once, if it asks); cargo's cache is
# target/kernel-floor/build. HOST: the same architecture; `ssh HOST` without a password; `sudo`
# without one, for the platform tests; the tools CI's platform job installs
# (.github/workflows/ci.yml), exfatprogs without exfat-fuse, so that exFAT mounts with the
# kernel's driver, on root's PATH (/usr/sbin), where the script looks for them. Nothing is fetched from the internet, here or on HOST. The tests are built
# and run in /var/tmp/duscope-kernel-floor-<user> ($KERNEL_FLOOR_DIR for another parent than
# /var/tmp), the same path here and on HOST, outside target/: removed when the script exits,
# unless --keep (its floor/run.sh runs the tests again); a run killed before it could remove the
# directory leaves it, and the next refuses to start until it is removed. Each test's environment
# is in /tmp, where the testkit makes it: a mount a test leaves in one is named, and the run
# fails. The modules the run loads on HOST for the filesystems it probes stay loaded. The whole
# output goes to target/kernel-floor/<host>-<commit>.log; the summary (the kernel, the commit
# with its subject and tree, each binary's counts, the filesystems without a driver, what
# skipped, the time each step took) to stdout. A copy of the repository committed again, as a
# CI job may make one, has another commit but the same tree. Exit status: 0 when every test
# passed as the user and as root, 1 when one did not or left a mount, 2 when nothing could be
# run.
set -euo pipefail

usage() {
  sed -n '2,/^set -euo/p' "$0" | sed '$d; s/^# \{0,1\}//' >&"$1"
  exit "$2"
}

die() {
  echo "kernel-floor: $*" >&2
  exit 2
}

keep=0 here=0 host=
while (( $# )); do
  case $1 in
    --keep) keep=1 ;;
    --here) here=1 ;;
    -h | --help) usage 1 0 ;;
    -*) echo "kernel-floor: unknown option $1" >&2; usage 2 2 ;;
    *) [[ -z $host ]] || usage 2 2; host=$1 ;;
  esac
  shift
done
(( here )) && [[ -n $host ]] && usage 2 2
(( here )) || [[ -n $host ]] || usage 2 2

cd "$(dirname "$0")/.."
top=$PWD
[[ $(uname -s) == Linux ]] || die "it builds on Linux, for musl"
command -v jq > /dev/null || die "it needs jq (just setup installs it)"
command -v musl-gcc > /dev/null || die "it needs musl-gcc (just setup installs musl-tools)"
arch=$(uname -m)
target="$arch-unknown-linux-musl"
installed=$(rustup target list --installed)
grep -qx "$target" <<< "$installed" || die "no $target target: just setup adds it"

# A command line on HOST, or here.
on_host() {
  if (( here )); then
    bash -c "$1"
  else
    ssh -o BatchMode=yes -o ConnectTimeout=20 "$host" "$1"
  fi
}

# The mount points in test environments there, one a line, sorted. The testkit makes each
# environment in /tmp, whatever TMPDIR is, so none of them is below the run's directory.
environment_mounts() {
  # shellcheck disable=SC2016 # it is expanded there
  on_host 'awk -v at="$(readlink -f /tmp)/duscope-test-" '\''index($2, at) == 1 { print $2 }'\'' /proc/self/mounts' \
    | LC_ALL=C sort
}

# Those of AFTER that are not in BEFORE, each a list of environment_mounts: new_mounts BEFORE AFTER.
new_mounts() {
  LC_ALL=C comm -13 <(printf '%s\n' "$1") <(printf '%s\n' "$2")
}

where=${host:-here}
their_arch=$(on_host 'uname -m') || die "$where does not answer: ssh -o BatchMode=yes $where"
[[ $their_arch == "$arch" ]] || die "$where is $their_arch, this machine $arch: the binaries are for $target"

# The platform tests of the justfile's list but macOS's, and how many of them it expects on Linux.
recipe=$(sed -n '/^platform-tests:/,/^[^[:space:]]/p' justfile)
mapfile -t platform < <(
  sed -n '/^[[:space:]]*tests=($/,/^[[:space:]]*)$/p' <<< "$recipe" | sed '1d;$d' \
    | tr -s '[:space:]' '\n' | grep -v -e '^$' -e macos
)
expected=$(sed -n 's/^[[:space:]]*\*) expected=\([0-9]*\).*/\1/p' <<< "$recipe")
(( ${#platform[@]} )) && [[ -n $expected ]] \
  || die "found no Linux list in the justfile's platform-tests recipe"
# The filesystems CI's platform job probes the kernel for.
filesystems=$(sed -n '/^[[:space:]]*for fs in /,/; do$/p' .github/workflows/ci.yml \
  | sed 's/^[[:space:]]*for fs in //; s/; do$//; s/\\$//' | tr -s '[:space:]' ' ')
[[ $filesystems == *btrfs* ]] || die "found no filesystem probe in ci.yml's platform job"
# The floor, and the tests of the list left out by name, each with why; the summary names each.
# A name the justfile no longer holds stops the run, so that a renamed test meets a decision
# here. The symbol test never runs here: it is left out of the list. The HFS+ test is left out
# on HOST alone, where HOST lacks its tool (run.sh checks there).
floor_version=5.10
symbol_test=p5_sec_22b_the_release_binary_imports_no_network_socket_or_resolver_call
symbol_why="it reads a dynamically linked binary's imports, which this static musl build has none of; CI's platform job runs it on the glibc build"
hfsplus_test=p5_test_01_linux_hfsplus_is_foreign_with_links_and_case_unknown
for name in "$symbol_test" "$hfsplus_test"; do
  grep -qx -- "$name" < <(printf '%s\n' "${platform[@]}") \
    || die "the justfile's list has no $name: update the tests kernel-floor.sh leaves out by name"
done
kept=()
for name in "${platform[@]}"; do
  [[ $name == "$symbol_test" ]] || kept+=("$name")
done
platform=("${kept[@]}")

commit=$(git rev-parse HEAD)
short=${commit:0:12}
subject=$(git log -1 --format=%s "$commit")
tree=$(git rev-parse "$commit^{tree}")
[[ -z $(git status --porcelain --untracked-files=no) ]] \
  || echo "kernel-floor: the run is of commit $short; uncommitted changes are left out" >&2

# The commit's files, at a path that is the same here and on HOST: a test that reads the files
# beside its source (a golden, a document) reads them by the path it was built at.
src="${KERNEL_FLOOR_DIR:-/var/tmp}/duscope-kernel-floor-$(id -un)"
mkdir -m 700 -- "$src" 2> /dev/null \
  || die "$src exists: another run's, or one kept with --keep; remove it first"
stage=$(mktemp -d "${TMPDIR:-/tmp}/kernel-floor.XXXXXX")
leave=0
finish() {
  rm -rf -- "$stage"
  # Here, the run's directory is the build's: left when kept, or when a test left a mount in it.
  if (( here && (keep || leave) )); then return; fi
  rm -rf --one-file-system -- "$src"
}
trap finish EXIT
git archive "$commit" | tar -x -C "$src"

# Cargo's build of ARGS... in the commit's files, its executables listed in FILE as crate,
# kind, name, whether a test, path: build FILE ARGS...
build() {
  local list=$1
  shift
  if ! (cd "$src" && CARGO_TARGET_DIR="$top/target/kernel-floor/build" cargo test --locked \
    --offline --target "$target" --no-run --message-format=json-render-diagnostics "$@") \
    > "$stage/build.json"; then
    die "the build failed; it is offline: run cargo fetch --locked once if a crate is missing"
  fi
  jq -r 'select(.reason == "compiler-artifact" and .executable != null)
    | [(.manifest_path | split("/") | .[-2]), .target.kind[0], .target.name,
       (.profile.test | tostring), .executable] | @tsv' "$stage/build.json" > "$list"
}

started=$SECONDS
echo "kernel-floor: building duscope-walk's tests, and the workspace's in release, for $target" >&2
build "$stage/debug.tsv" -p duscope-walk
build "$stage/release.tsv" --release --workspace
built=$((SECONDS - started))

# A target directory's layout, so that the testkit finds beside each test binary what it looks
# for: the duscope binary in the profile directory, the CACHEDIR.TAG above, where it builds the
# fixture tree. user.list names the binaries run whole as the user, root.list those holding a
# platform test, run as root, each by its path below target/.
floor="$src/floor"
mkdir -p "$floor/target/debug/deps" "$floor/target/release/deps"
printf 'Signature: 8a477f597d28d172789f06886806bc55\n' > "$floor/target/CACHEDIR.TAG"
: > "$floor/user.list"
: > "$floor/root.list"
while IFS=$'\t' read -r crate kind name test exe; do
  [[ $crate == duscope-walk && $test == true ]] || continue
  cp -- "$exe" "$floor/target/debug/deps/$crate.$kind-$name"
  echo "debug/deps/$crate.$kind-$name" >> "$floor/user.list"
done < "$stage/debug.tsv"
found=0
while IFS=$'\t' read -r crate kind name test exe; do
  if [[ $test == false ]]; then
    [[ $crate/$kind/$name == duscope/bin/duscope ]] && cp -- "$exe" "$floor/target/release/duscope"
    continue
  fi
  listed=$("$exe" --ignored --exact --list "${platform[@]}") \
    || die "$crate.$kind-$name could not list its tests here"
  count=$(grep -c ': test$' <<< "$listed" || true)
  if (( count )); then
    cp -- "$exe" "$floor/target/release/deps/$crate.$kind-$name"
    echo "release/deps/$crate.$kind-$name" >> "$floor/root.list"
    found=$((found + count))
  fi
done < "$stage/release.tsv"
[[ -s $floor/user.list ]] || die "the build made no test binary of duscope-walk"
[[ -x $floor/target/release/duscope ]] || die "the build made no duscope binary"
(( found == expected - 1 )) \
  || die "$found of the justfile's $expected Linux platform tests found, less $symbol_test, which is left out; update its list"

# What runs there. Every line the summary reads starts `kernel-floor-`.
cat > "$floor/run.sh" << 'RUN'
#!/usr/bin/env bash
# Runs the test binaries kernel-floor.sh put beside it: run.sh [PLATFORM_TEST...], with
# FILESYSTEMS the ones to probe the kernel for, and HFSPLUS_TEST the test to skip by name where
# this machine lacks its tool.
set -uo pipefail
dir=$(cd "$(dirname "$0")" && pwd)
export TMPDIR="$dir/tmp" CI=true
mkdir -p "$TMPDIR"
# shellcheck source=/dev/null
os=$(. /etc/os-release 2> /dev/null && echo "${PRETTY_NAME:-}")
echo "kernel-floor-kernel Linux $(uname -r) $(uname -m), ${os:-unknown}, $(nproc) CPUs"
status=0
# PHASE BINARY ARGS...: the output of BINARY, a path below target/, then its result.
run() {
  local phase=$1 name=${2##*/} rc=0
  local log="$dir/$phase-$name.log"
  shift 2
  echo "kernel-floor-run $phase $name"
  timeout -k 30 3600 "$@" < /dev/null > "$log" 2>&1 || rc=$?
  cat -- "$log"
  echo "kernel-floor-result $phase $name rc=$rc $(grep -a '^test result:' "$log" | tail -1)"
  grep -a '^skipped:' "$log" | sort -u | sed "s/^/kernel-floor-skipped $phase $name /"
  (( rc == 0 )) || status=1
}
while read -r binary; do
  run user "$binary" "$dir/target/$binary"
done < "$dir/user.list"
if sudo -n true 2> /dev/null; then
  # As CI's platform job: each filesystem loaded if it is a module, by its name, then as the
  # kernel asks for it; the parts of the tests that mount one still missing skip.
  missing=()
  for fs in ${FILESYSTEMS:?}; do
    grep -qw "$fs" /proc/filesystems || sudo -n modprobe -q "$fs" || sudo -n modprobe -q "fs-$fs" || true
    grep -qw "$fs" /proc/filesystems || missing+=("$fs")
  done
  echo "kernel-floor-missing ${missing[*]}"
  # A test skipped by name, with why, where root's PATH has no tool for it; any other tool
  # missing fails its test.
  names=("$@")
  skip() {
    echo "kernel-floor-skipped-test $1 $2"
    local kept=() name
    for name in "${names[@]}"; do
      [[ $name == "$1" ]] || kept+=("$name")
    done
    names=("${kept[@]}")
  }
  sudo -n sh -c 'command -v mkfs.hfsplus' > /dev/null \
    || skip "${HFSPLUS_TEST:?}" "no mkfs.hfsplus here (hfsprogs)"
  while read -r binary; do
    run root "$binary" sudo -n env CI=true DUSCOPE_TEST_PLATFORM=1 \
      DUSCOPE_TEST_MISSING_FS="${missing[*]}" TMPDIR="$TMPDIR" \
      "$dir/target/$binary" --ignored --exact "${names[@]}"
  done < "$dir/root.list"
  sudo -n chown -R "$(id -u):$(id -g)" -- "$dir"
else
  echo "kernel-floor-noroot"
  status=1
fi
exit "$status"
RUN
chmod +x "$floor/run.sh"

# Those already there are another run's: on this machine, or on HOST.
mounts_before=$(environment_mounts) || die "could not read the mounts on $where"

qsrc=$(printf %q "$src")
started=$SECONDS
size=$(du -sh "$src" | cut -f1)
if (( ! here )); then
  on_host "mkdir -m 700 -- $qsrc" \
    || die "could not make $src on $where: another run's, or one kept with --keep; remove it first"
  echo "kernel-floor: copying $size, the commit's files and the test binaries, to $where:$src" >&2
  tar -C "$src" -czf - . | on_host "tar -xzf - -C $qsrc" \
    || die "could not copy the binaries to $where:$src"
fi
copied=$((SECONDS - started))

mkdir -p target/kernel-floor
log="target/kernel-floor/${where//[^A-Za-z0-9._-]/_}-$short.log"
started=$SECONDS
set +e
on_host "FILESYSTEMS=$(printf %q "$filesystems") HFSPLUS_TEST=$hfsplus_test $qsrc/floor/run.sh $(printf '%q ' "${platform[@]}")" \
  2>&1 | tee "$log" | sed -un 's/^kernel-floor-run \([a-z]*\) \(.*\)/kernel-floor: \1: \2/p' >&2
rc=${PIPESTATUS[0]}
set -e
ran=$((SECONDS - started))

# One another run mounted since and still holds is named too: nothing tells whose test made it.
if mounts_after=$(environment_mounts); then
  left=$(new_mounts "$mounts_before" "$mounts_after")
  if [[ -n $left ]]; then
    echo "kernel-floor: a test left a mount in its environment on $where: ${left//$'\n'/, }; unmount it, then remove the environment" >&2
    rc=1
  fi
else
  echo "kernel-floor: could not read the mounts on $where after the tests" >&2
  rc=1
fi

if (( keep )); then
  echo "kernel-floor: kept $where:$src (floor/run.sh runs the tests again)" >&2
elif on_host "grep -qF $(printf %q " $src/") /proc/self/mounts"; then
  echo "kernel-floor: a test left a mount under $where:$src; unmount it, then remove the directory" >&2
  leave=1
  rc=1
else
  on_host "if sudo -n true 2> /dev/null; then sudo -n rm -rf --one-file-system -- $qsrc; else chmod -R u+rwx -- $qsrc; rm -rf --one-file-system -- $qsrc; fi" \
    || echo "kernel-floor: could not remove $where:$src" >&2
fi

echo "kernel-floor: $where: $(sed -n 's/^kernel-floor-kernel //p' "$log")"
kernel=$(sed -n 's/^kernel-floor-kernel Linux \([0-9]*\.[0-9]*\).*/\1/p' "$log")
[[ -z $kernel || $kernel == "$floor_version" ]] \
  || echo "kernel-floor: Linux $kernel is not the floor, $floor_version: the run says nothing of $floor_version"
echo "kernel-floor: commit $short ($subject), tree ${tree:0:12}"
if (( here )); then
  echo "kernel-floor: $target, $size of tests and files, run in place"
else
  echo "kernel-floor: $target, $size of tests and files copied"
fi
by_name=$(( $(grep -ac '^kernel-floor-skipped-test ' "$log" || true) + 1 ))
echo "kernel-floor: as the user, duscope-walk's tests (debug); as root, the justfile's $expected Linux platform tests, $by_name skipped by name (release)"
while read -r _ phase name code result; do
  counts=${result#test result: }
  [[ -n $counts ]] || counts="no result"
  [[ $code == rc=0 ]] || counts="$counts ($code)"
  printf 'kernel-floor: %-4s %-30s %s\n' "$phase" "$name" "$counts"
done < <(grep -a '^kernel-floor-result ' "$log" || true)
if grep -aq '^kernel-floor-noroot' "$log"; then
  echo "kernel-floor: root: not run, no passwordless sudo on $where"
fi
missing=$(sed -n 's/^kernel-floor-missing //p' "$log")
[[ -z $missing ]] || echo "kernel-floor: root: no driver in this kernel for $missing"
echo "kernel-floor: root: skipped by name: $symbol_test: $symbol_why"
{ grep -a '^kernel-floor-skipped-test ' "$log" || true; } | cut -d' ' -f2- \
  | sed 's/^\([^ ]*\) /kernel-floor: root: skipped by name: \1: /'
{ grep -a '^kernel-floor-skipped ' "$log" || true; } | cut -d' ' -f2,4- | sort -u \
  | sed 's/^\([a-z]*\) /kernel-floor: \1: /'
{ grep -aE '^test .* FAILED$' "$log" || true; } | sort -u | sed 's/^/kernel-floor: /'
echo "kernel-floor: built in ${built}s, copied in ${copied}s, ran in ${ran}s; the log: $log"
if (( rc == 0 )); then
  echo "kernel-floor: PASS"
else
  echo "kernel-floor: FAIL"
  exit 1
fi
