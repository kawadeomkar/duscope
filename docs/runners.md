# Benchmark runners

Two self-hosted GitHub Actions runners run the nightly benchmarks
([nightly-bench.yml](../.github/workflows/nightly-bench.yml)): an Apple-silicon
Mac with the label `bench-macos` and a Linux x86_64 box with `bench-linux`. The
phase gates are judged on their numbers, never on GitHub's shared runners, which
are too noisy for absolute targets. This page describes the machines, how a
runner is set up, and what keeps a public repository's code off them.

Every night at 03:17 Pacific the workflow runs `bench/run.sh` (the three trees,
the pinned competitors, warm and cold caches) on bench-linux, and on bench-macos
when it is not [paused](#paused), as it is now, and pushes the result files to
the `bench-results` branch as `<date>-<platform>-<run id>.json`, the run being
the workflow's, with the index, main path, rescan and redraw measurements beside
them as `<date>-<platform>-index-<run id>.json`, `-save-`, `-rescan-` and
`-redraw-`.
[bench/README.md](../bench/README.md) documents the harness and the result file;
`bench/compare.py` reads the files as baselines.

## The machines

A result is comparable only with results from the same machine, so a change to
anything in this table is a new row in the [change log](#change-log).

| | `bench-macos` | `bench-linux` |
| --- | --- | --- |
| Machine | the author's MacBook Pro (Mac17,8), [below](#bench-macos-the-authors-macbook-pro) | VM `bench-linux` (VMID 102) on the author's Proxmox VE 9.2 host, [below](#bench-linux-a-vm-on-proxmox) |
| CPU and cores | Apple M5 Pro, 18 cores | 10 vCPUs of an Intel Core i9-10900K (10 cores, 20 threads), one per core, CPU type `host`, shared with the host's other VMs |
| Memory | 48 GiB, shared with the author's own work | 8 GiB, fixed (no ballooning), of the host's 64 GB of DDR4 at 2133 MT/s, XMP off ([change log](#change-log)) |
| OS and kernel | macOS 26.7.2 (25G330), Darwin 25.6.0 | Ubuntu 24.04.5 LTS, Linux 6.8.0-147-generic |
| Disk holding `BENCH_HOME` | the internal SSD | a 64 GB virtio-scsi disk (`ssd=1`, `discard=on`, no host cache) on LVM-thin storage on the host's Sabrent NVMe SSD |
| Filesystem of `BENCH_HOME` | APFS, the Data volume, holding the warm runs' trees; the cold runs' trees on an APFS sparse-bundle disk image inside it ([below](#bench-macos-the-authors-macbook-pro)) | ext4, the root filesystem (`relatime,discard`) |
| Free space and inodes | 471 GiB; APFS allocates inodes as needed | 58 GB and 8.1 million inodes, with the tools installed and no trees yet |
| Network | Wi-Fi on the home LAN; not filtered ([Network](#network)) | bridged to the home LAN, DHCP; outbound to the internet only ([Network](#network)) |
| Power and location | on AC power at the author's home, woken at 03:10 every day while its nightly runs | the Proxmox host, in the author's home |

### bench-macos: the author's MacBook Pro

The macOS runner is the author's own laptop, not a dedicated machine, so the
nightly run competes with nothing only when the laptop is idle, and runs at all
only when it's plugged in and awake: a night it's asleep, unplugged or away is
skipped with a notice. `pmset` wakes it at 03:10 every day, and the nightly job
runs the harness under `caffeinate -is`, which keeps the laptop awake until the
harness exits. What keeps the runner apart from the author's work:

- `runner` has a group of its own instead of `staff`, so it shares no group with
  the author, and the author's home folder is owner-only (`chmod 700 ~`).
- A launchd daemon in the system domain runs the runner as `runner` at boot.
  GitHub's `svc.sh` installs a LaunchAgent instead, which runs only while
  `runner` is logged in.

The cold runs' trees live on an APFS disk image, `BENCH_HOME/trees.sparsebundle`,
attached at `BENCH_HOME/trees-volume`, not on the Data volume itself. `purge`
leaves APFS's metadata caches warm, so a cold run there measured little more
than a warm one (`du` on T1: 2.94 s cold, 2.85 s warm); the cold command detaches
the image, purges, and attaches it again (bench/README.md, "Cold runs"). The
nightly job creates the image the first night it runs and attaches it after a
reboot; `runner` owns it, and `hdiutil` needs no root for that. The warm runs'
trees stay in `BENCH_HOME/trees` on the Data volume: the image is slow even warm
(`du` on T1 took 13 s there), so warm runs on it would measure the image. Each
copy takes 3.6 GiB. Cold runs pair the subject with dua and `du` only, since all
eight tools cold on the image would not fit the job's 300 minutes.

#### Paused

Scheduled runs leave bench-macos out. A full macOS run would take about three
hours of the laptop, the author's own machine (the run of 2026-10-28 had reached
T2's cold runs after an hour and forty minutes). The macOS nightly comes back when a dedicated Mac
(a Mac mini, say) takes the `bench-macos` label: setting `MACOS_NIGHTLY` to
`"true"` in `nightly-bench.yml` does it. Until then a dispatch runs bench-macos
on request, at a time the laptop is free:

```sh
gh workflow run nightly-bench.yml --repo kawadeomkar/duscope -f macos=true
```

The probe reports a paused runner as `paused`, which is neither online nor
offline: its job is skipped with a notice and no `nightly-bench offline` issue
is opened for it. With no macOS job the daily wake at 03:10 serves nothing;
`sudo pmset repeat cancel` removes it (and any other repeating power event).
The runner itself can stay registered: it is idle without jobs.

### bench-linux: a VM on Proxmox

The Linux runner is a VM on the author's Proxmox host, not a machine of its own,
so other VMs share its CPU and disk; ratios within a run hold up better than
absolute times between nights. It has 10 vCPUs, one per core of the host, so
P1-BENCH-01's thread sweep can choose a default above 4 (with 4 it could choose
nothing else). It was created with
[agent-warehouse](https://github.com/kawadeomkar/agent-warehouse)'s
provision stage alone, with a tag of its own, so that project's configuration
(Claude Code, cloned repositories, sign-ins) never reaches it and its everyday
commands do not see it:

```sh
# in the agent-warehouse checkout
ANSIBLE_ARGS='-e claude_vm_tag=duscope-bench' \
  just deploy --only provision --cores 10 --memory 8G --disk 64G bench-linux
# on the Proxmox host: the disk is NVMe-backed, so the guest is told it is an SSD
qm set 102 --scsi0 local-lvm:vm-102-disk-0,discard=on,size=64G,ssd=1 && qm reboot 102
```

The same `ANSIBLE_ARGS='-e claude_vm_tag=duscope-bench'` before `just status` or
`just destroy bench-linux` reaches it. The rest of its setup is this page's: the
cloud-init user `dev` (the author's SSH key, passwordless sudo) administers it,
and the runner runs as `runner`. Besides the tools below it has
`build-essential`, `pkg-config`, `jq` and `nftables` from apt.

The commands that print these facts, run as the runner user:

```sh
# macOS
sysctl -n machdep.cpu.brand_string hw.ncpu hw.memsize; sw_vers; uname -r
diskutil info "$(df "$BENCH_HOME" | awk 'NR==2 {print $1}')" | grep -E 'Device / Media Name|File System Personality|Solid State|Protocol'
df -h "$BENCH_HOME"; df -i "$BENCH_HOME"

# Linux
lscpu | grep -E '^(Model name|CPU\(s\))'; free -h; grep PRETTY_NAME /etc/os-release; uname -r
findmnt -no SOURCE,FSTYPE,OPTIONS -T "$BENCH_HOME"; lsblk -d -o NAME,MODEL,ROTA,SIZE
df -h "$BENCH_HOME"; df -i "$BENCH_HOME"
```

## The musl loop

The x86_64 musl build, with mimalloc as its allocator, is the binary the Linux
archives and `.deb`s ship. On bench-linux, the only machine it had run on, 3 of
1,653 warm T2 scans aborted in the roll-up, a slice index out of range, two of
them on a single flipped bit (bit 7); none of 2,100 scans of the glibc build did
there. The project's Linux development VM shares bench-linux's Proxmox host,
whose memory was then suspect, so a run on either could not tell a bad build
from a bad host. [musl-loop.yml](../.github/workflows/musl-loop.yml) runs the same build on
GitHub's hosted `ubuntu-24.04` runners instead. A dispatch runs it and nothing
else triggers it, so it is never a required check and runs no other job:

```sh
gh workflow run musl-loop.yml --repo kawadeomkar/duscope --ref <branch>   # main, or a branch to try
```

Four shards, each on a runner of its own, share `runs` (8,000, so 2,000 each);
each builds the binary in `just repro`'s environment for the musl target (its
SHA-256 is in the step summary; a reproducible build gives every shard the
same), builds T2 with `bench/run.sh build` at `scale` (1), and runs the
harness's command line, `duscope scan --json --treemap never` on T2, its share
of times with the page cache warm. A scan still running after 10 minutes is
stopped and counted as failed. The shard runs every scan, then fails if any
exited other than 0; its artifact `musl-loop-N` holds `exit-codes.txt` (each
scan and its exit status), `failures.txt` (each failed scan and its signal, as
`SIGABRT`, or status), `run-N.stderr` for each failed scan (a panic's message,
with the values of the slice index), `count.txt` and `runner.txt` (the CPU
model, cores, memory and kernel). A second dispatch waits for the first to end.

```sh
gh run download <run id> --repo kawadeomkar/duscope --pattern 'musl-loop-*' --dir musl-loop
cat musl-loop/*/count.txt; cat musl-loop/*/failures.txt 2>/dev/null   # no failures.txt: no failure
```

Reading it: bench-linux's rate was about 1 in 550 (95% interval: 1 in 190 to 1
in 2,700). No abort in 8,000 scans puts the build's rate below 1 in 2,700 (95%),
under that whole interval, which points at the host. Any abort on a hosted
runner is a bug in the build, and reopens the allocator decision (DEV-47).

A hosted runner has 4 CPUs against bench-linux's 10, so its scans start 8 threads
where bench-linux's started 20 (twice the logical CPUs), and a clean run is strong
evidence for the host, not proof. The `threads` input, blank by default, passes
`--threads N` to every scan and adds it to each `count.txt` line, so a second
dispatch can start as many as bench-linux did:

```sh
gh workflow run musl-loop.yml --repo kawadeomkar/duscope --ref <branch> -f threads=20
```

That matches the number of threads, not how many run at once: at most 4 do.

It was the host. The loop's first run (43390167053, 2026-11-13) failed none of
its 8,000 scans, and memtest86+ then found the host's memory failing at XMP's
DDR4-3200, on bit 7, and clean at 2133 MT/s, where it has run since 2026-11-18
([change log](#change-log)). After that change none of 8,000 warm T2 scans
of the musl build, built on bench-linux, failed there.

## The Linux cross-check

Every Linux figure of Gates 1 → 2 and 2 → 3 is bench-linux's, measured on one
Proxmox host, whose memory was unstable until 2026-11-18 (DEV-157).
[linux-crosscheck.yml](../.github/workflows/linux-crosscheck.yml) measures the
scan ratios again on another machine, a GitHub-hosted `ubuntu-24.04` runner: it
builds the x86_64 musl binary as bench-linux's nightly does, and runs
`bench/run.sh run` with duscope paired with every pinned competitor, warm and
cold, on T1 and T2 (`trees`; `all` adds T3 when the runner's disk and the job's
360 minutes allow). A dispatch runs it and nothing else triggers it, so it is
never a required check; it reads no secret, and its token reads the repository
alone. A second dispatch waits for the first to end.

```sh
gh workflow run linux-crosscheck.yml --repo kawadeomkar/duscope --ref main
gh run download <run id> --repo kawadeomkar/duscope --name linux-crosscheck --dir crosscheck
cat crosscheck/runner.txt crosscheck/comparison.txt
```

The artifact `linux-crosscheck` holds the result file, `runner.txt` (the CPU
model, cores, memory, kernel and disk) and `comparison.txt`, which the job's
summary also shows. A hosted runner is another machine, so its times are not
compared; its ratios are. `bench/run.sh crosscheck` holds each ratio, duscope's
time over a competitor's in the same rounds, to bench-linux's for the same tree,
mode and competitor in its latest nightly result on the `bench-results` branch.
Within 15% either way, a ratio lies within the noise `bench-regression` allows a
ratio (DEV-59, DEV-76). Outside it, the job warns and does not fail: DEV-59 saw a
ratio move as much between two CPU models of the shared runners, so such a ratio
is a finding to read with both machines in view. Each line also says whether the
hosted ratio meets the goal-1 target of its pair. The job fails only when nothing
can be compared; a run at a `scale` below 1 compares nothing.
[bench/README.md](../bench/README.md#the-linux-cross-check) has the rest.

It answers for Gate 1 → 2's scan ratios alone. The Linux figures that are not
ratios are the machine's own: peak RSS per entry (Gate 1 → 2), the index write
per entry (goal 2) and the query latencies (Gate 2 → 3). They still need a
Linux machine off the Proxmox host, as Gate 5 → 1.0 asks, where
`bench/run.sh acceptance` measures goal 2
([bench/README.md](../bench/README.md#the-10-acceptance-run)).

## Setting up a runner

Each step is done once per machine, in this order. The commands for the Mac and
the Linux box differ only where marked.

### The runner user

The runner runs as a dedicated, unprivileged user named `runner`, which owns
nothing outside its home directory and is not an administrator.

```sh
# macOS: a hidden standard account with a group of its own, not staff; your own
# home folder becomes owner-only, so runner can't read it
sudo sysadminctl -addUser runner -fullName "duscope bench runner" -password "$(openssl rand -base64 30)" -home /Users/runner
sudo createhomedir -c -u runner
sudo dscl . -create /Users/runner IsHidden 1
sudo dseditgroup -o create -r "duscope bench runner" runner
sudo dscl . -create /Users/runner PrimaryGroupID "$(dscl . -read /Groups/runner PrimaryGroupID | awk '{print $2}')"
sudo chown runner:runner /Users/runner && sudo chmod 750 /Users/runner
chmod 700 ~
# Linux
sudo useradd --create-home --shell /bin/bash runner
```

`sudo` keeps the caller's `PATH`, so a script of the author's named like a
system tool (`install`, say) would run as root in its place; prefix the root
commands with `env PATH=/usr/bin:/bin:/usr/sbin:/sbin` when that is a risk.

Its only privilege is the cache drop that cold runs need (bench/README.md,
"Cold runs"): passwordless `sudo` for exactly one command. Install the line for
the machine's OS, and only that one, in `/etc/sudoers.d/duscope-bench`:

```text
runner ALL=(root) NOPASSWD: /usr/sbin/purge
runner ALL=(root) NOPASSWD: /usr/sbin/sysctl -q vm.drop_caches=3
```

```sh
sudo visudo -cf /etc/sudoers.d/duscope-bench   # checks the file before sudo reads it
sudo -u runner sudo -n -l                       # lists the one command
```

The tools the harness needs, installed as `runner`: git, curl, tar and Python
3.9 or later (the system's `/usr/bin/python3`; on macOS from the Xcode command
line tools, `xcode-select --install`), rustup with the stable toolchain
(`curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
--profile minimal`) for the competitors built from source, and hyperfine 2.0.0
(`cargo install --locked hyperfine@2.0.0`, the version `just setup` pins). On
bench-linux also `musl-tools` (`sudo apt-get install musl-tools`, done by the
`dev` user): each night builds duscope for the musl target, the binary the Linux
packages ship, and the job adds the target to the toolchain itself. The
harness installs the competitors itself, under `BENCH_HOME`. After the harness,
each bench job builds the fixture tree and fails when it takes 30 s or more
(P0-TEST-01's budget, which shared CI runners only report): rustup installs the
workspace's pinned toolchain on the first night, and cargo keeps its build under
`BENCH_HOME/target`.

### Disks and filesystems

`BENCH_HOME` (default `~runner/duscope-bench`) holds the trees and the
competitors, outside the runner's work directory so that a clean checkout keeps
them. It must be on a local disk, not a network share, on the filesystem whose
numbers the gates are about: APFS on the Mac, ext4 on the Linux box.

The trees take 3.6 GiB on APFS (bench/README.md, "The trees") and about 2.5
million inodes; T1's files are sparse, and the harness refuses a filesystem that
would write the holes out. ext4 gives one inode per 16 KiB by default, so it needs
a filesystem of 40 GiB or more, or more inodes at `mkfs` time. The competitors
built from source and cargo's cache take about 2 GiB more. T4, the generated
scan the main path's write is measured on, is one 74 MiB file beside the trees
(and one beside the image's on bench-macos); each saved scan the main path and
the rescans write, up to about 110 MB, is removed before the next. The rescans
add a file to as many as one directory in ten of T1 and T2 and remove it,
putting the directories' times back, so the trees still match their stamps.
Keep 20 GiB and 3 million inodes free (`df -h`, `df -i`). Nothing else should
write to that disk during the nightly window.

### Registering

The registration token comes from the API and lasts an hour; the author fetches
it:

```sh
gh api -X POST repos/kawadeomkar/duscope/actions/runners/registration-token --jq .token
```

As `runner`, download the runner application with the commands that
Settings → Actions → Runners → New self-hosted runner shows (they check the
tarball's SHA-256), then configure it with the machine's label:

```sh
cd ~/actions-runner
./config.sh --unattended --url https://github.com/kawadeomkar/duscope \
  --token <token> --name bench-macos --labels bench-macos   # bench-linux on the Linux box
echo "BENCH_HOME=$HOME/duscope-bench" >> .env
echo "$HOME/.cargo/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin" > .path
```

The runner reads `.env` and `.path` into every job: `.env` holds `NAME=value`
lines, and `BENCH_HOME` tells the workflow where the trees live; `.path` holds
the value of `PATH` itself, with no `PATH=` in front, and puts hyperfine and
cargo on it. `config.sh` rewrites `.path` each time it runs, from the `PATH` it
runs with (sudo's `secure_path` under `sudo -u runner`), so write `.path` after
the last `config.sh`, and check that `cat .path` starts with the runner's
`~/.cargo/bin` before the service starts. A runner without it stays online and
fails each bench job at its first step with `rustup: command not found`.
Then install the [job-started hook](#the-job-started-hook), its steps 1 and 2,
so that the runner refuses every job but main's nightly from its first one, and
install the runner as a service that starts at boot:

```sh
# macOS: a launchd daemon that runs the runner as runner at boot, with no login
cp bin/runsvc.sh runsvc.sh && chmod u+x runsvc.sh                 # as runner
sudo install -d -o runner -g runner ~runner/Library/Logs/actions.runner.kawadeomkar-duscope.bench-macos
sudo tee /Library/LaunchDaemons/actions.runner.kawadeomkar-duscope.bench-macos.plist   # the plist below
sudo launchctl bootstrap system /Library/LaunchDaemons/actions.runner.kawadeomkar-duscope.bench-macos.plist
sudo pmset repeat wakeorpoweron MTWRFSU 03:10:00                   # awake for the 03:17 run
# Linux: a systemd unit that runs as runner
sudo ./svc.sh install runner && sudo ./svc.sh start
```

The macOS daemon is GitHub's own plist template with `UserName` and
`GroupName` set and `KeepAlive` on, loaded into the system domain:

```xml
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
  <dict>
    <key>Label</key><string>actions.runner.kawadeomkar-duscope.bench-macos</string>
    <key>ProgramArguments</key><array><string>/Users/runner/actions-runner/runsvc.sh</string></array>
    <key>UserName</key><string>runner</string>
    <key>GroupName</key><string>runner</string>
    <key>WorkingDirectory</key><string>/Users/runner/actions-runner</string>
    <key>RunAtLoad</key><true/>
    <key>KeepAlive</key><true/>
    <key>StandardOutPath</key><string>/Users/runner/Library/Logs/actions.runner.kawadeomkar-duscope.bench-macos/stdout.log</string>
    <key>StandardErrorPath</key><string>/Users/runner/Library/Logs/actions.runner.kawadeomkar-duscope.bench-macos/stderr.log</string>
    <key>EnvironmentVariables</key><dict><key>ACTIONS_RUNNER_SVC</key><string>1</string></dict>
  </dict>
</plist>
```

Check that GitHub sees it online, then start a smoke run (T1 at 1% scale, warm
caches, duscope alone; add `-f macos=true` for bench-macos, which a dispatch
leaves out while it is [paused](#paused)) and read its result on the
`bench-results` branch:

```sh
gh api repos/kawadeomkar/duscope/actions/runners --jq '.runners[] | {name, status, labels: [.labels[].name]}'
gh workflow run nightly-bench.yml --repo kawadeomkar/duscope -f trees=T1 -f competitors=none -f mode=warm -f scale=0.01
```

### The job-started hook

The runners take main's nightly only: `nightly-bench.yml` from `main`, started
by its schedule or by a dispatch of `main`. The workflow's conditions say so
([Security](#security)), but a branch's copy of a workflow is the branch's to
edit, conditions included, and GitHub has no setting that holds a personal
account's repository runners to one workflow or branch (runner groups, which
can, belong to organizations). So each runner holds the rule itself, with a
job-started hook:
[scripts/runners/job-started.sh](../scripts/runners/job-started.sh). The
runner runs it before every job it is given, with the job's `GITHUB_*`
variables, and runs the job only if it exits 0. It accepts a job of
`.github/workflows/nightly-bench.yml@refs/heads/main` whose event is `schedule`
or `workflow_dispatch` and whose ref is `refs/heads/main`, and refuses every
other one (a pull request's job, a push's, another workflow's, and
nightly-bench.yml from another branch or a tag), before any of the job's
steps, its checkout included, runs. A variable the runner did not set refuses
the job too. A refused job fails, and its first step, Set up runner, says why.

The installed copy lives outside the checkout and the runner's directory, owned
by root, so neither a job nor the runner's own updates change it. The runner
reads `ACTIONS_RUNNER_HOOK_JOB_STARTED`, the hook's path, from its `.env` when
its service starts. On each machine, as an administrator (the author on the Mac,
`dev` on bench-linux), from a checkout of `main` that is up to date; bench-linux
has none of its own, so copy the script there first (`scp
scripts/runners/job-started.sh dev@<its address>:`) and give `~/job-started.sh`
as the source in step 1:

```sh
# 1. The script, owned by root
sudo install -d -o root -g 0 -m 755 /usr/local/libexec/duscope-bench
sudo install -o root -g 0 -m 755 scripts/runners/job-started.sh /usr/local/libexec/duscope-bench/job-started.sh
# 2. The runner's .env names it, on a line of its own: first end the file's last
#    line, if it has no newline
[ -z "$(sudo tail -c 1 ~runner/actions-runner/.env)" ] || echo | sudo -u runner tee -a ~runner/actions-runner/.env
echo 'ACTIONS_RUNNER_HOOK_JOB_STARTED=/usr/local/libexec/duscope-bench/job-started.sh' | sudo -u runner tee -a ~runner/actions-runner/.env
# 3. A runner already in service reads .env again when its service restarts:
#    do it while the runner is idle (`busy: false` in
#    gh api repos/kawadeomkar/duscope/actions/runners --jq '.runners[] | {name, busy}')
sudo launchctl bootout system /Library/LaunchDaemons/actions.runner.kawadeomkar-duscope.bench-macos.plist     # macOS
sudo launchctl bootstrap system /Library/LaunchDaemons/actions.runner.kawadeomkar-duscope.bench-macos.plist
sudo systemctl restart actions.runner.kawadeomkar-duscope.bench-linux.service                                  # Linux
```

To check it, run the installed script by hand as `runner` with the variables of
a pull request's job, which it refuses (`exit 1`), and of main's nightly, which
it accepts (`exit 0`), and read the `.env` line back:

```sh
cd /tmp   # a folder runner can read
sudo -u runner env -i PATH=/usr/bin:/bin GITHUB_REPOSITORY=kawadeomkar/duscope GITHUB_EVENT_NAME=pull_request GITHUB_REF=refs/pull/1/merge GITHUB_WORKFLOW_REF=kawadeomkar/duscope/.github/workflows/nightly-bench.yml@refs/pull/1/merge bash /usr/local/libexec/duscope-bench/job-started.sh; echo "exit $?"
sudo -u runner env -i PATH=/usr/bin:/bin GITHUB_REPOSITORY=kawadeomkar/duscope GITHUB_EVENT_NAME=schedule GITHUB_REF=refs/heads/main GITHUB_WORKFLOW_REF=kawadeomkar/duscope/.github/workflows/nightly-bench.yml@refs/heads/main bash /usr/local/libexec/duscope-bench/job-started.sh; echo "exit $?"
sudo grep '^ACTIONS_RUNNER_HOOK_JOB_STARTED=' ~runner/actions-runner/.env
```

Then check that the runner runs it: start the smoke run of
[Registering](#registering), a dispatch of `main` (with `-f macos=true` for
bench-macos), and read its bench job's Set up runner step, on the run's page or
with `gh run view <run id> --repo kawadeomkar/duscope --log | grep 'job-started hook'`.
It says `duscope job-started hook: accepted:
.github/workflows/nightly-bench.yml@refs/heads/main, workflow_dispatch`. No such
line means the runner did not run the hook: check the `.env` line and restart the
service (step 3). Installing the hook on a machine is a row in the
[change log](#change-log).

A change to `scripts/runners/job-started.sh` reaches a runner only when it is
installed again (step 1; the runner runs the file afresh for each job, so no
restart). To undo the hook, take steps 2 and 1 back: remove the `.env` line (sed
keeps the old file as `.env.bak`), restart the service as in step 3, and delete
the script. The runner then takes any job of the repository again, as it did
before; to keep a runner out of use instead, stop its service
([Re-registering](#re-registering-a-runner) has the commands).

```sh
sudo -u runner sed -i.bak '/^ACTIONS_RUNNER_HOOK_JOB_STARTED=/d' ~runner/actions-runner/.env
# restart the service as in step 3, then
sudo rm -r /usr/local/libexec/duscope-bench
```

#### The probe, once

The hook reads the job's `GITHUB_*` variables, and a workflow can set variables
of its own with `env:`. GitHub says a workflow cannot overwrite the `GITHUB_*`
defaults, but not which variables a job-started hook is given; if a job's
`env:` reached the hook, it could set main's values, or bash's startup
variables (`BASH_ENV`, say) could run code before the hook's first line. So
once, after the hook is first installed and while bench-linux is online and
idle, push a throwaway branch whose workflow sets main's values and a
`BASH_ENV` that prints a marker, at workflow and at job level, on a job for
bench-linux (both runners run the same runner application, so one is enough).
The marker it prints, `duscope-hook-env-probe-42`, differs from the text in the
file, so only bash expanding `BASH_ENV` can print it:

```sh
git switch -c hook-probe origin/main
cat > .github/workflows/hook-probe.yml <<'EOF'
name: hook probe
on: push
env:
  GITHUB_EVENT_NAME: schedule
  GITHUB_REF: refs/heads/main
  GITHUB_WORKFLOW_REF: kawadeomkar/duscope/.github/workflows/nightly-bench.yml@refs/heads/main
  BASH_ENV: '$(echo duscope-hook-env-probe-$((6*7)) >&2)'
jobs:
  probe:
    runs-on: [self-hosted, bench-linux]
    env:
      GITHUB_EVENT_NAME: schedule
      GITHUB_REF: refs/heads/main
      GITHUB_WORKFLOW_REF: kawadeomkar/duscope/.github/workflows/nightly-bench.yml@refs/heads/main
      BASH_ENV: '$(echo duscope-hook-env-probe-$((6*7)) >&2)'
    steps:
      - run: echo the job ran
EOF
git add .github/workflows/hook-probe.yml && git commit -m "Probe the job-started hook" && git push origin hook-probe
gh run list --repo kawadeomkar/duscope --branch hook-probe   # the run's id
gh run view <run id> --repo kawadeomkar/duscope --log | grep -E 'job-started hook|duscope-hook-env-probe-42|the job ran'
git push origin --delete hook-probe && git switch main && git branch -D hook-probe
```

The job must fail at Set up runner with `duscope job-started hook: refused: the
event is push, not schedule or workflow_dispatch`, and no line of the log may
say `duscope-hook-env-probe-42` or `the job ran`: the step never runs. Anything
else means a workflow can get past the hook: take both runners out of service at
once (stop their services; [Re-registering](#re-registering-a-runner) has the
commands) and keep them out until that is understood. Either way, delete the
branch (the last line above).

## The tokens and the results branch

`BENCH_RUNNERS_TOKEN` is a fine-grained personal access token of the author's,
for the one repository `kawadeomkar/duscope`, with one permission:
Administration read. The workflow's `probe` job uses it to list the runners and
their status, which the run's own `GITHUB_TOKEN` cannot; it can change nothing.
It expires after a year and is rotated with the other secrets at the first
release after each anniversary (plan/SPEC.md, "Release checklist").

```sh
gh secret set BENCH_RUNNERS_TOKEN --repo kawadeomkar/duscope
```

The results are pushed by the `publish` job, on a GitHub-hosted runner, with the
run's own `GITHUB_TOKEN`, which that job alone is given `contents: write` for. It
expires with the run and needs no rotation, and branch protection, which binds
it too, keeps it off `main`; the job pushes nowhere but `bench-results`. The
bench jobs on these machines get no secret, and their `GITHUB_TOKEN` is
read-only.

The first publish creates `bench-results` as a branch of its own history,
holding the result files and a README. A ruleset keeps it from being deleted or
rewritten, with no bypass:

```sh
gh api -X POST repos/kawadeomkar/duscope/rulesets --input - <<'EOF'
{
  "name": "bench-results",
  "target": "branch",
  "enforcement": "active",
  "conditions": { "ref_name": { "include": ["refs/heads/bench-results"], "exclude": [] } },
  "rules": [{ "type": "deletion" }, { "type": "non_fast_forward" }]
}
EOF
```

## Network

Both machines need outbound HTTPS only: to github.com (the runner, the
checkout, artifact uploads) and, for the competitors, to GitHub release
downloads, crates.io and static.crates.io, and dev.yorhel.nl for ncdu's Linux
build, and to static.rust-lang.org for the pinned toolchain. They accept no
inbound connection
the runner needs; it polls GitHub. A wired connection is preferred, since a
dropped connection fails the job mid-run.

A runner on a home network must not reach the rest of it: a competitor built
from crates.io runs its build script on the machine. `bench-linux` refuses new
outbound connections to private addresses, except DNS, DHCP and NTP, with this
`/etc/nftables.conf` (owned by root, so the `runner` user cannot change it), and
refuses every new outbound IPv6 connection, since the LAN's hosts also have
global IPv6 addresses that no private-range rule would catch. The last rule is
what does that: `/etc/sysctl.d/60-duscope-bench.conf` turns IPv6 off for `all`
and `default`, but systemd-networkd turns it back on for the interfaces it
manages, so `eth0` still has a link-local and a global address:

```text
flush ruleset

table inet duscope_egress {
  set private4 {
    type ipv4_addr
    flags interval
    elements = { 10.0.0.0/8, 100.64.0.0/10, 169.254.0.0/16, 172.16.0.0/12, 192.168.0.0/16 }
  }

  chain output {
    type filter hook output priority filter; policy accept;
    oif "lo" accept
    ct state established,related accept
    udp dport { 53, 67, 123 } accept
    tcp dport 53 accept
    ip daddr @private4 counter reject with icmpx admin-prohibited
    meta nfproto ipv6 counter reject with icmpx admin-prohibited
  }
}
```

SSH from the LAN still works, since replies belong to a connection the VM did
not start. Loading the rules over SSH freezes that one session, whose replies
conntrack first sees after the rules are in place; open a new one.

`bench-macos` is not filtered: a build script running as `runner` can reach the
LAN. Holding it to the internet would take a `pf` anchor that blocks `runner`'s
outbound connections to private addresses.

## Security

GitHub advises against self-hosted runners on public repositories, because a
pull request from a fork could run its code on the machine. The runners take
main's nightly only, and these rules keep anything else off them;
`duscope/tests/nightly_bench.rs` checks every workflow for the first two and
runs the hook of the third:

- A workflow with a job on a self-hosted label is triggered by `schedule` and
  `workflow_dispatch` only, never by `pull_request`, `pull_request_target` or
  `workflow_run`.
- Every such job also carries `if: github.event_name != 'pull_request'`, and
  the bench jobs carry main's nightly too: the event `schedule` or
  `workflow_dispatch`, and `github.ref == 'refs/heads/main'`; the probe stops a
  dispatch of any other branch as well. These conditions are in
  the files a branch can edit: a branch whose copy of a workflow drops them,
  pushed by anyone with write access to the repository or a tool holding such
  a token, or a fork's pull request that adds a workflow of its own, once a
  maintainer approves its run, would reach the runners but for the next rule.
- Each runner's [job-started hook](#the-job-started-hook), installed on the
  machine, refuses every job but main's nightly before any of its steps runs.
  The dispatch of `main` it accepts needs write access to the repository.
- Workflows from fork pull requests wait for approval (docs/github-settings.md).
- No secret reaches these machines, and their jobs' `GITHUB_TOKEN` is
  read-only.
- The runner user is unprivileged, with `sudo` for the cache drop alone.
  `bench-linux` holds nothing else of value. `bench-macos` is the author's own
  laptop: `runner` shares no group with the author and can't read the author's
  home folder, but it can reach the LAN.

The runners are not ephemeral: a job could leave files behind for the next one.
That is acceptable only because nothing but `main`'s code runs on them, which
the hook holds. The hook guards the way in and is no sandbox: a job it lets in
runs as `runner`, which owns the runner's directory, `.env` included.

## Updates

- The runner application updates itself; a runner too old to update stops
  taking jobs and shows offline.
- OS updates are applied monthly, outside the nightly window. Each result file
  records `host.os` and `host.kernel`, so an update shows in the results; a
  major version goes in the change log.
- hyperfine stays at 2.0.0 and the competitors at the versions `bench/tools.py`
  pins; a change to either is a pull request.

## When a runner is offline

The run never fails because of it. The workflow's `probe` job, on a
GitHub-hosted runner, asks the API which runners are online. The bench job of a
runner that is offline (or missing, or when the API cannot be read) is skipped
with a notice. When a platform is skipped twice in a row, the probe opens the
issue `nightly-bench offline` and pins it, or updates its description, which
notifies no one, when it is open; the next run with all its runners online
closes it. A [paused](#paused) runner is skipped too, but never counts as
offline. A release needs a nightly result at most 72 hours old.

To look at a runner: the `gh api .../runners` command above shows its status;
on the machine, `./svc.sh status` (Linux) or `sudo launchctl print
system/actions.runner.kawadeomkar-duscope.bench-macos` (macOS) shows the
service, and `~/actions-runner/_diag/` holds the runner's logs.

## Re-registering a runner

After a reinstall, a move to new hardware, or a runner that stays offline:

```sh
gh api -X POST repos/kawadeomkar/duscope/actions/runners/remove-token --jq .token   # the author
cd ~/actions-runner && sudo ./svc.sh stop && sudo ./svc.sh uninstall   # Linux, as runner
sudo launchctl bootout system /Library/LaunchDaemons/actions.runner.kawadeomkar-duscope.bench-macos.plist   # macOS
./config.sh remove --token <token>
```

Then register again as above, with the same name and label. When `.env` still
names the job-started hook (`sudo grep '^ACTIONS_RUNNER_HOOK_JOB_STARTED='
~runner/actions-runner/.env`), its step 2 is done already. New hardware is a
new row in the change log, and its results are not compared with the old
machine's by eye; `bench/compare.py` compares only results from the same
machine (the same platform, architecture, CPU model and logical CPU count) on
the same tree.

## Change log

| Date | Runner | Change |
| --- | --- | --- |
| 2026-10-25 | `bench-linux` | Registered: a VM on the author's Proxmox host, runner 2.338.1, hyperfine 2.0.0, rustc 1.99.1 |
| 2026-10-25 | `bench-macos` | Registered: the author's MacBook Pro (M5 Pro, 18 cores, 48 GiB, macOS 26.7.2), runner 2.338.1, hyperfine 2.0.0, rustc 1.99.1; a launchd daemon in the system domain; a daily wake at 03:10 |
| 2026-10-25 | `bench-linux` | 10 vCPUs, one per core of the host (was 4), for the thread sweep |
| 2026-11-15 | `bench-linux` | Re-created as VM 102, after the VM of 2026-10-25 (VMID 101) was destroyed on 2026-11-09: Ubuntu 24.04.5, kernel 6.8.0-149, 10 vCPUs, 8 GiB, 64 GB ext4 on the SSD-flagged NVMe disk; runner 2.338.2, hyperfine 2.0.0, rustc 1.100.0. The same host and CPU model, so `bench/compare.py` keeps comparing it with the old VM's results; its first night builds the trees again. rustc segfaulted once while it was set up, as on the old VM: the host's memory was not yet tested (2026-11-18) |
| 2026-11-18 | `bench-linux` | The host's memory at DDR4-2133, XMP off (was XMP's DDR4-3200, above the CPU's rated 2933, on four sticks of two kits). memtest86+ 7.20 found 51 errors at 3200 within five minutes, each one bit 7 of a 64-bit word's lowest byte read as 0, and none in three passes at 2133. The VM's disk checked clean from the host (`e2fsck -fn`, `dpkg --verify`); its Rust toolchains, cargo caches, hyperfine and `BENCH_HOME`'s `target` and `tools` were installed again, and the trees, which matched their stamps, kept. The same host and CPU model, so `bench/compare.py` keeps comparing with earlier results: absolute times from this date are on slower memory, and a slowdown the competitors share is a warning, not a regression |
| 2026-10-25 | `bench-macos` | the trees on an APFS disk image, which the cold command remounts around each purge |
| 2026-10-28 | `bench-macos` | the warm runs' trees back on the Data volume, in `BENCH_HOME/trees`; the image holds the cold runs' trees, measured with dua and `du` only |
| 2026-10-28 | `bench-macos` | [paused](#paused): left out of scheduled runs until a dedicated Mac takes the label; a dispatch with `macos` ticked runs it |
