---
name: verify-walk-order
description: Model-check duscope's parallel directory walk with TLC. It proves, for every interleaving of the workers within the configs' bounds, that a scan says "finished" only after every batch and DirClosed of every directory reached the sink, that the sink sees each directory's entry before anything of it and its DirClosed last, once, and that the walk always ends. Use before merging any change to crates/duscope-walk/src/scheduler.rs, to the jobs, counters, event channel or deliver() of crates/duscope-walk/src/lib.rs, or to ScanEvent's order in crates/duscope-walk/src/entry.rs.
---

# Verify the walk's event order and completion

## The promise, and the harm when it breaks

**Property.** `walk()` delivers the root's entry first. After that, a directory's entry always comes before
its entries, its Skipped and its DirClosed; nothing of a directory comes after its DirClosed; and each entry and
DirClosed comes once. A walk that returns `Ok` has delivered every batch of every directory, and the walk always
ends, with `Ok`, or with `Cancelled` once cancel is set.

**Harm.** `Arena::push` (crates/duscope-core/src/arena.rs) builds the index from these events in the order they
arrive. If an entry arrives before its parent, or a batch arrives after its directory closed, sizes are filed
under the wrong directory. If `Event::Finished` arrives before the last batch, the scan saves an index with
directories missing. Either way the user sees wrong totals with no error, and the rescan, diff and clean verbs
then work from those totals.

**Why tests miss it.** The walk's tests run real trees, and the bad orders need a thief to steal a job, or a stat
job to finish, at one particular moment. TLC tries every order of the model's atomic steps.

## Does the change touch the verified code?

Last confirmed against: the commit `P5-WALK-21: …` squash-merges as, 2027-01-01, its three files below read there,
with each name the table below cites found in them and the five safety configs passing. P5-WALK-21 left the model as
it was: in lib.rs alone, it changes how the walk tells one mount from another (`MetMounts`,
`Walk::decide`); no send, push, pop, steal, counter or check moves, and `deliver` keeps its order. So did, since
766fd3f4, P5-WALK-20 (one mount table for a walk), P5-CORE-28A (two functions that ask a terminal) and P5-DOC-03A (a
comment), in lib.rs too. 766fd3f4 is the commit `P5-CORE-34: …` squash-merged as, which logs a root whose volume
cannot be read (`unread_volume`), adds a function that names the folders macOS's privacy protections keep, and says
in ScanEvent's doc where an `Error` arrives; none of it touches the model. Before it, P5-WALK-19 added the rounds of
folders with more than one hard link (`HardLinks`: `adopt` parks such a link with no job, and `walk_with`, at each
`Event::Finished`, decides the links that wait, lists the later ones and injects a read of each first one); the
model mirrors them (`Park`, `Linked`, `parked`, `rounds`, `M_resolve`, `M_reinject`, tree E and the `linked`
config), and `scheduler.rs` is unchanged. A change to these files that merged after 766fd3f4 and before P5-WALK-21,
and is not named here, is not covered: read its diff too. Run, with
`base=$(git log -1 --format=%h --grep='^P5-WALK-21: ' origin/main)`:

    git diff --stat "$base" -- crates/duscope-walk/src/scheduler.rs crates/duscope-walk/src/lib.rs crates/duscope-walk/src/entry.rs

If it lists nothing, the model still describes the code; stop here. If it lists a file, read the diff of the
functions in this table. The change touches the model if it does any of these:
- adds, removes or moves a channel send, a deque push, pop or steal, a `pending` or `parts` change, a
  `stop`, `cancel` or `idle` check, or a link that waits (`HardLinks::meet`) or its decision;
- adds a job kind or an event;
- changes the order in which `deliver` hands a batch to the sink.

Changes elsewhere in `lib.rs` leave the model alone unless they do one of those things. That includes the
providers, the excludes, `follow_links`, mounts, volumes, counters and the ids.

A change that drops or moves either `fence(SeqCst)` of the idle handshake (scheduler.rs `wake_worker`'s and
`worker_loop`'s) leaves the model as it is, and `check.sh` still passes; but the wake-ups then lose what "Scope"
says about them, so read such a change against that paragraph.

| Model (Walk.tla) | Code at that commit |
|---|---|
| `injector`, `deque`, `W_injector`, `W_pop`, `W_steal` | scheduler.rs `find_job`: the injector, its own newest job, then each stealer's oldest |
| `W_loop`, `W_idle`, `W_park`, `W_unidle`, `W_found`, `idle`, `token` | scheduler.rs `worker_loop`: the `stop` check, the idle store and its `fence(SeqCst)` (no step of its own), the second `find_job`, `park`, the idle reset after the park and after a job the second look found, a steal's `wake_worker` |
| `WakeWorker` (`WW_first`, `WW_cas`, `WW_unpark`) | scheduler.rs `wake_worker`: its `fence(SeqCst)` (no step of its own), the cursor and the compare-exchange, `unpark` |
| `StopPool` | scheduler.rs `PoolShared::stop`, `wake_workers` |
| `SD_push` | scheduler.rs `schedule_jobs`: push each job, then one `wake_worker` |
| `M_inject` | lib.rs `walk_with`: `pool.inject` of the root's read; scheduler.rs `Pool::inject` |
| `M_recv`, `M_cancel`, `M_finish`, `M_drop`, `M_join`, `result` | lib.rs `walk_with`'s loop, `pool.finish` and its answer (the model never sets `out_of_ids`); scheduler.rs `shut_down` |
| `M_recv`'s `finished` branch, `M_resolve`, `M_reinject`, `M_more`, `rounds` | lib.rs `walk_with`'s `Event::Finished` arm: `HardLinks::resolve`, the listed links' Skipped and DirClosed, `break true` when no link waits or none is entered, `pending.fetch_add`, then `pool.inject` of each entered link |
| `log` starting with the root's entry | lib.rs `walk_with`: `sink(ScanEvent::Entry(entry))` of the root, before the pool starts |
| `Deliver` | lib.rs `deliver` |
| `W_run`, `W_pend`, `W_finished`, `pending` | lib.rs `Walk::run`: the cancel check, the job, `pending.fetch_sub` and `Event::Finished` |
| `W_run`'s stat branch | lib.rs `Walk::stat`: `adopt`, `send`, then `finish_part` |
| `R_chunk`, `R_split` | lib.rs `Walk::read_dir`: the `flush` closure, `send_chunk`, its `split_off(all = false)` |
| `R_end`, `R_split2` | lib.rs `Walk::read_dir` after the provider returns: `if stopped`, `split_off(all = true)`, `send`, then `finish_part` or `release_fd` |
| `ReadJobs` | lib.rs `Walk::adopt`: a ReadDir job per directory entered, none for a link of a folder with more than one hard link |
| `parked` (in `R_chunk`, `R_end` and `W_run`'s stat branch), `Park`, `Linked` | lib.rs `HardLinks::meet`, from `adopt`: a link of a folder with more than one hard link waits, or is listed at once when its folder is decided (as `Skip`) |
| `Send` (`SD_pending`, `SD_send`, `SD_push`) | lib.rs `Walk::send`: `pending.fetch_add`, the batch's send, `schedule_jobs` |
| `P_part`, `P_close`, `parts` | lib.rs `Walk::finish_part`, `Split::parts` |

Each label is one atomic step: at most one shared operation of the code, plus the worker's own bookkeeping,
which no other thread sees. Keep it that way when you edit the model (see "A real bug or a modelling error?").
Two labels take a lock of `HardLinks` beside another operation, which no other step can tell apart from two
steps: a link's `meet` rides with the read's `adopt` (`R_chunk`, `R_end`, `W_run`'s stat branch), and only
workers add to `parked` while main reads it only once `pending` is 0; `M_resolve` decides and counts in one
step, as with `pending` at 0 no worker holds a job until the round injects one.

## Run it

    .claude/skills/verify-walk-order/check.sh                  # the five safety configs, about 2 min
    .claude/skills/verify-walk-order/check.sh fast             # one config
    .claude/skills/verify-walk-order/check.sh ends threewide   # the slow two, a few minutes each
    .claude/skills/verify-walk-order/check.sh --mutants        # after any edit of Walk.tla

Run the five safety configs on every change that touches the model; add `ends threewide` before a merge
that changes the scheduler or adds a loop that can repeat (a retry, a spin, a wait). `linked` checks
`WalkEnds` itself: the rounds of hard-linked folders are a loop of main's.

The script needs a JDK (11 or later; `java` on `PATH`) and `tla2tools.jar` 1.7.4. When the jar is missing, it
prints the command that fetches it into `~/.cache/duscope-formal/`, and it checks the jar's sha256 on every run.
It copies the model to a temporary directory, translates the PlusCal there, and runs TLC on `MCWalk.tla` with
each config. The repository is left unchanged. Exit 0 means every config passed.

| Config | Tree (MCWalk.tla) | Workers | Channel bound | Cancel | Checks | States | Time |
|---|---|---|---|---|---|---|---|
| `fast` | A | 2 | 4 (2 × threads, as the code) | no | invariants, deadlock | 4.5 M | 15 s |
| `cancel` | A | 2 | 4 | at any moment | invariants, deadlock | 14.4 M | 42 s |
| `block` | B | 2 | 1 (every send can block) | no | invariants, deadlock | 1.0 M | 4 s |
| `three` | C | 3 | 6 | no | invariants, deadlock | 11.6 M | 25 s |
| `linked` | E | 2 | 4 | no | invariants, deadlock, `WalkEnds` | 673 K | 26 s |
| `ends` | A | 2 | 4 | no | the above and `WalkEnds` | 4.5 M | 2.5 min |
| `threewide` | D | 3 | 6 | no | invariants, deadlock | 88 M | 3.5 min |

Times are from an 18-core Apple M5 Pro with TLC's `-workers auto`; `DUSCOPE_TLC_WORKERS=<n>` sets the
count. The trees:
- **A** (four directories): the root is streamed. Its first flush lists dir 1 and leaves a stat job that finds
  dir 2 while the read goes on; its last batch lists dir 3, which is skipped. Dir 1 is read whole with one stat
  job. Both the root and dir 1 are split, so each is closed by whichever part ends last.
- **B** (three directories): dir 1, below the root, is streamed. Its flush leaves a stat job that finds dir 2,
  and its end leaves another, so the read and two stat jobs race to close it.
- **C** (two directories): the root, read whole, lists dir 1. A steal from the injector wakes a second worker,
  whose steal of dir 1's read wakes a third.
- **D** (three directories): as C with a dir 2, so all three workers can hold a job at once.
- **E** (four directories): links of folders with more than one hard link. The root, read whole, lists dirs
  1 and 2, links that wait with no job. The first `Finished` reads dir 1 and lists dir 2, a later link. Dir
  1's read leaves a stat job that finds dir 3, a link that waits for the second `Finished`, which reads it.

Every hang in this model is a deadlock: no step spins, and a wake-up is a token that a park consumes. So the
deadlock check in every config catches a walk that never ends. `ends` checks `WalkEnds` itself, which matters
once a change adds a loop that can repeat without blocking (a retry, a spin, a poll).

## Read the result

`PASS fast (… distinct states, … s)`: TLC tried every order of the model's steps in that config, and no property
failed and nothing deadlocked.

`FAIL`: the script stops at the first failing config and prints:
- TLC's error, for example `Invariant ParentFirst is violated` or `Deadlock reached`;
- the trace, one line per step (by `trace.awk`): the process that moved (`worker 0`, `main`, `ctrl-c`), the
  label it ran, and what the step changed: `sink += …` for events delivered, and the channel, the deques, the
  injector, `pending`, `parts`, the idle flags and tokens. A message reads `batch 0 {1}` (dir 0's batch listing
  dir 1), `batch 1 closes`, `close 1` or `finished`; a job reads `read 1` or `stat 1/1.1` (dir, chunk, stat
  job);
- where every process stands at the end: for a deadlock, where each one waits.

It also saves TLC's whole output under `$TMPDIR` (`duscope-tlc-<config>.out`), every variable at every step.
A failure with no trace is an error in the model itself; the script prints TLC's message.
Read every TLC result with the pstack
**`/statechart`** skill:
- for a violation, it tells the shortest path to it in plain words;
- for a pass, it draws a chart of how the walk moves between states.

Only the user can start `/statechart`; an agent cannot invoke it. Ask the user to run it on the saved
output, and meanwhile read the one-line-per-step trace yourself.

Each step of a trace names a label (`pc`). Use the table above to turn it into the code's words, for example:
"worker 1 stole dir 2's read before worker 0 sent the batch that lists dir 2".

The properties are at the end of `Walk.tla`:

| Property | Says |
|---|---|
| `ParentFirst` | a directory's batches, Skipped and DirClosed come after its own entry |
| `ClosedLast` | nothing of a directory comes after its DirClosed; it closes once |
| `EntryOnce` | each directory's entry is delivered once |
| `FinishedOnce` | `Event::Finished` is sent at most once a round (`finishedSent <= rounds + 1`): a second one before main counts its round breaks it; one sent inside a round after main counted it is left to `Complete`, which fails as soon as it would end the walk early |
| `Complete` | a walk that returns `Ok` delivered every directory's close and every batch |
| `WalkEnds` (temporal), deadlock | the walk always ends; nothing waits forever |
| `TypeOK` | the model's own sanity: the channel stays within its bound, counters stay natural |

## A real bug or a modelling error?

A trace is a real bug when every step in it is a step the code can take, in that order. Each label must be one
atomic operation of the code: an atomic read-modify-write, a channel send or receive, a deque push, pop or steal,
an atomic store, a park or an unpark. It is a modelling error when the trace depends on one of these:
- a label that does two shared operations the code does separately, or one operation split in two;
- a tree that no provider can produce (the `ASSUME` in Walk.tla rejects a directory listed twice);
- an order the model allows and the code forbids, or the reverse.

Fix a modelling error in the model and say what was wrong. Never weaken a property, shrink a tree or drop a
config to make a real bug pass. Report it, with the trace told in the code's words, and leave the product code
as it is unless the user asks for a fix.

## When the change is meant to change the walk

1. Mirror the change in `Walk.tla`, as one label per atomic operation, with a comment that names the code.
2. Run `check.sh --write-translation`, then `check.sh`. Read any failure as above.
3. Run `check.sh --mutants`. Every mutant must be `killed`.
   - A `STALE` mutant no longer applies to the new model. Remake its patch so that it still makes the code
     change its header describes: `diff -u --label Walk.tla --label Walk.tla Walk.tla <mutated copy>`, under
     the same header lines. Edit only the PlusCal; check.sh translates the mutated copy itself.
   - A `WRONG` mutant failed, but on another property than its header expects. Read its trace. If the
     failure is real, rewrite the header to tell what TLC finds. Every property must keep at least one
     mutant that fails it.
   - A `SURVIVED` mutant means the model no longer catches that code change. Find out why before going on.
4. Update the table above: labels and functions, each statement in words, never a line number
   (duscope/tests/skills.rs fails on one).
5. Move "Last confirmed against" to the commit you checked. Do this only after you have confirmed that the
   model describes the code at that commit, never just because `check.sh` passed.

If a new mechanism is outside the model (a second channel, a new kind of job, a lock), add it as labels and a
property, and add a mutant that the new property catches.

## Mutants: each check is seen to fail

`check.sh --mutants` applies each patch in `mutants/` to a copy of the model and expects the failure its header
names:

| Mutant | The code change it stands for | Config | Caught by |
|---|---|---|---|
| `jobs-before-batch` | `Walk::send` schedules the jobs before it sends the batch listing them | `fast` | `ParentFirst` |
| `close-before-last-batch` | `read_dir` calls `finish_part` before its last `send` | `fast` | `ClosedLast` |
| `chunk-entries-resent` | `send_chunk` clones its entries instead of taking them | `fast` | `EntryOnce` |
| `finished-after-load` | `Walk::run` tests a separate `pending.load() == 0`, not `fetch_sub`'s result | `fast` | `FinishedOnce` |
| `decrement-before-work` | `Walk::run` does its `fetch_sub` before the job | `fast` | `Complete` |
| `pending-after-push` | `Walk::send` counts its jobs after scheduling them: an early `Finished`, then a second | `fast` | `FinishedOnce` (or `Complete`) |
| `steal-without-taking` | a steal that leaves the job in the peer's deque: one directory read twice | `fast` | `ClosedLast` (or `EntryOnce`) |
| `nonatomic-decrement` | `fetch_sub` replaced by a load and a store: a send's `fetch_add` is lost, `Finished` goes early | `fast` | `TypeOK` (pending below 0), or deadlock |
| `unbounded-batch-send` | `Walk::send` queues its batch without waiting for room in the channel | `block` | `TypeOK` (the bound) |
| `park-without-second-look` | `worker_loop` parks right after its idle store: a lost wake-up | `fast` | deadlock |
| `park-without-second-look-ends` | the same park, with TLC's deadlock check off (`# tlc: -deadlock`) | `ends` | `WalkEnds` |
| `break-with-links-waiting` | `walk_with` breaks at the first `Event::Finished` with links still waiting | `linked` | `Complete` |
| `parked-read-early` | `adopt` gives a link that waits a ReadDir job as well: read at once, and again when decided | `linked` | `ClosedLast` (or `EntryOnce`) |
| `inject-before-pending` | `walk_with` injects a round's reads before it counts them | `linked` | `TypeOK` (pending below 0), or `FinishedOnce`, `Complete` |

Every property is failed by at least one mutant. Where a mutant can break two properties, TLC reports the one
it reaches in fewer steps, so its `# expect:` names both.

Each patch starts with `# config:` (the config it runs), `# expect:` (a regular expression for TLC's error
line) and, if needed, `# tlc:` (extra TLC flags).

## Scope: what a pass means

A pass covers the model within the configs' bounds: the five trees of `MCWalk.tla` (at most four directories),
2 workers on trees A, B and E, 3 workers on trees C and D, a channel bound of 1 (tree B) or 2 × threads, cancel at
any moment on tree A, and `WalkEnds` checked on trees A and E only. A bug that needs a deeper or wider tree, a fourth
worker, or a longer streamed read than these is outside it. It assumes the following:
- **Sequential consistency.** TLC interleaves atomic steps, so the memory orderings (`Relaxed`, `AcqRel`,
  the `SeqCst` fences) are not checked. A review of the orderings at 83c68fb9 (by reading, a ThreadSanitizer
  run and litmus tests, not machine-checked) found the event order sound under Rust's memory model, and the
  code it covers is the same at the commit above:
  - `pending`: each job's `Relaxed` `fetch_add` (lib.rs `Walk::send`) comes before the push that publishes its
    jobs, whose `fence(Release)` pairs with the thief's `Acquire` load of `back` (crossbeam-deque 0.8.8,
    `Worker::push` and `Stealer::steal`), so it precedes any thief's `fetch_sub` in the counter's modification
    order;
  - `Finished`: every `fetch_sub` is `AcqRel` (lib.rs `Walk::run`) and `pending` sees only read-modify-writes, so
    the last one synchronizes with every earlier job;
  - a split directory: `parts` works the same way, and carries `errno` and `vanished` to the closer;
  - a link that waits: `HardLinks::meet` takes its mutex before the job's `fetch_sub`, and main reads the
    links under the same mutex only after it receives `Finished`, sent after the last `fetch_sub`; the
    round's `fetch_add` (`AcqRel`) comes before the `inject` that publishes its reads.

  **The idle-flag handshake is fenced.** The no-lost-wake-up result rests on it: a worker stores its `idle`
  flag, then looks again; a producer pushes, then compare-exchanges a flag. That is store buffering, and
  each side has its `fence(SeqCst)`: `worker_loop` between the idle store and the second `find_job`, and
  `wake_worker` before its compare-exchange (both in scheduler.rs), the path of
  `pool.inject`, `schedule_jobs` and a steal's wake-up alike. Whichever fence comes first in the fences'
  single total order, the side whose fence comes second sees the other's store: the second `find_job` sees
  the job, or the compare-exchange sees the flag (or a later write to it). So the outcome where both miss,
  which TLC's interleaving cannot produce, is forbidden under Rust's memory model too, and a pass covers
  those wake-ups. This rests on reading the fence rule, not on a machine check: the model has no fences, so
  `check.sh` passes with either one removed.
- **crossbeam behaves as documented.** `Injector`, `Worker`, `Stealer` and `Parker` are linearizable, and an
  unpark before a park is kept as a token. `Steal::Retry` is left out: it only makes `find_job` look again.
- **The listing is fixed.** It is ordered by directory number, and files are left out because they never change
  the order of events.
- **`shut_down`** stores `stop` and wakes every worker in one step.
- **A round decides every link that waits.** `HardLinks::resolve` decides the first waiting link's folder and
  each folder all of whose links wait, and leaves the others for a later round; the model decides them all at
  once. A link left waiting only adds a round, the same steps again. So the model sees the order of a round's
  events, not how many rounds a walk takes: in the code a folder whose other links lie outside the scan's root
  takes a round of its own, one folder at a time, which the model cannot show. What a round costs, and that it
  is no look at every link still waiting, is the walk's tests' (`p5_walk_19_each_round_costs_what_it_decides`).
  Which link of a folder is read and which are listed (the order of `resolve`) is outside the model too, which
  fixes them as `Linked`; the walk's tests check that choice.

Left out entirely:
- the ids running out (`TooManyDirectories`) and worker panics. The job that fails to allocate an id drops
  a directory's batch and `DirClosed` and still decrements `pending`, so `Finished` can come all the same;
  `walk_with` then answers `TooManyDirectories`, not `Ok`, as it checks `out_of_ids` beside `cancel`
  (lib.rs `walk_with`'s answer, since P5-WALK-08). The model has no ids, so its `ok` is the code's answer when they
  never run out, which takes about 4.3 billion directories in one walk;
- an `Error` as an event of its own: each names in its `dir` the directory whose read listed the entry, and
  travels in that directory's batch (the providers' `read_dir`, `follow_links` and `Walk::stat` fill the
  batch's errors), which `deliver` hands over as its entries, then its errors, then its close. So an `Error`
  arrives with the entries of the directory its `dir` names, before that directory's `DirClosed`, as
  ScanEvent's doc says, and the model's batches, which `ClosedLast` and `Complete` check, stand for it;
- symbolic links followed, excludes beyond "listed but not entered", mounts and volumes, counters and timers;
- `Arena::push` itself, and every layer above `walk()`.

Linux and macOS share this code (none of it is under `platform/`), so one model covers both.

## Last result

2027-01-01, on P5-REPO-02's branch, with TLC 1.7.4 and 4 workers on a Linux x86-64 virtual machine: every config
passes, `WalkEnds` included in `linked`, each with the state count given below. Walk.tla, the configs and the
mutants are unchanged, so `--mutants` was not run again. The run was not timed.

Earlier:

2027-01-01, on P5-CORE-34's branch, with TLC 1.7.4 on Temurin 21 (arm64), 8 TLC workers, on a busy host (load
average 30 to 45), hence times above the table's:
- **Every config passes:** `fast` 4,545,662 states in 104 s; `cancel` 14,434,173 in 416 s; `block` 987,054 in
  36 s; `three` 11,554,897 in 150 s; `linked` 673,435 in 92 s, `WalkEnds` included. The state counts are those of
  2026-12-29: Walk.tla is unchanged, so `--mutants` was not run again.

2026-12-29, on P5-WALK-19's branch, with TLC 1.7.4 on Temurin 21 (arm64), 8 TLC workers, load average 3:
- **Every config passes:** `fast` 4,545,662 states in 29 s; `cancel` 14,434,173 in 81 s; `block` 987,054 in
  11 s; `three` 11,554,897 in 44 s; `linked` 673,435 in 26 s, `WalkEnds` included. Trees A to D keep their
  state counts: with no link that waits, the new steps never run.
- **`--mutants`:** all 14 killed. `chunk-entries-resent` was remade for `R_end`'s new line; the three new
  ones fail `linked` as their headers say.

2026-12-10, against 7ff5d3b8 (P5-WALK-08, #348), with TLC 1.7.4 on Temurin 21 (arm64), on a busy host
(load average 10 to 14), hence times above the table's:
- **Every config passes:** `fast` 4,545,662 states in 21 s; `cancel` 14,434,173 in 47 s; `block` 987,054 in
  9 s; `three` 11,554,897 in 30 s; `ends` 4,545,662 in 160 s; `threewide` 87,966,790 in 207 s. The state
  counts are those at 83c68fb9: P5-WALK-08's fences add no step under TLC's interleaving. Within these
  bounds the walk keeps its promise in every interleaving. No finding.
- **`--mutants`:** all 11 killed, in 85 s with `-workers auto`.
- **A real break is caught** (2026-12-09, at 83c68fb9; `Walk::send` is the same at 7ff5d3b8). In a scratch
  clone at 83c68fb9, `Walk::send` was changed to call `scheduler::schedule_jobs` before `shared.events.send`,
  and the change was mirrored in `Send` (`SD_push` before `SD_send`). All four safety configs failed
  `ParentFirst` within 1 s. The trace in `fast`, in the code's words:
  1. Worker 0 reads the root's first chunk.
  2. Its `send` pushes dir 1's read before sending the root's batch.
  3. Worker 1, not yet parked, steals dir 1's read and sends dir 1's batch.
  4. Main delivers dir 1's batch while worker 0 is still in `schedule_jobs`, before the root's batch, which
     carries dir 1's entry.

  The clone was then deleted, and `fast` passed again here.
