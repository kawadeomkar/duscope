------------------------------- MODULE Walk -------------------------------
(***************************************************************************)
(* duscope's parallel walk, as a PlusCal model for the TLC model checker. *)
(*                                                                         *)
(* Code: crates/duscope-walk/src/scheduler.rs (the work-stealing pool) and *)
(* crates/duscope-walk/src/lib.rs (walk_with, Walk::run, read_dir,         *)
(* send_chunk, split_off, stat, send, finish_part, deliver, HardLinks),    *)
(* at the sync                                                             *)
(* commit that SKILL.md records. Each label is one atomic step of the      *)
(* code, and its comment names the code it stands for.                     *)
(*                                                                         *)
(* The promise (ScanEvent's doc, crates/duscope-walk/src/entry.rs): the    *)
(* sink sees the root's entry first, a directory's entry before anything   *)
(* of the directory, and the directory's DirClosed after all of it, once.  *)
(* A walk that returns Ok has delivered every batch of every directory.    *)
(***************************************************************************)
EXTENDS Integers, Sequences, FiniteSets, TLC

CONSTANTS
    N,           \* threads: the workers are 0..N-1, as duscope-walk-<n>
    Cap,         \* the event channel's bound, threads * QUEUED_BATCHES_PER_WORKER
    Dirs,        \* the tree's directories, numbered; 0 is the root
    Chunks,      \* Chunks[d]: the batches reading d sends, in order (below)
    Skip,        \* directories listed but not entered (Batch::skipped)
    Park,        \* links of folders with more than one hard link: no job when listed
    Linked,      \* of those, the later links: listed at a Finished, never read
    AllowCancel  \* whether WalkOptions::cancel may be set during the walk

(***************************************************************************)
(* Chunks[d] is a sequence of records [dirs |-> D, stats |-> S].  Every    *)
(* record but the last is one flush of a streaming read (send_chunk); the  *)
(* last is the end of the read (read_dir's own batch), so a read that is   *)
(* not streamed (read_dir_split) has one record.  D is the subdirectories  *)
(* listed in that batch.  Each element of S is one Job::Stat batch of      *)
(* names the read left for later, given as the subdirectories its stat     *)
(* finds.  Files are left out: they never change the order of events.  A  *)
(* read that fails is a last record with no subdirectories.               *)
(***************************************************************************)

Root == 0
Workers == 0 .. (N - 1)
MainId == N                                   \* walk_with's thread: the sink
CtrlCSet == IF AllowCancel THEN {N + 1} ELSE {}  \* whoever sets cancel
Entered == (Dirs \ Skip) \ Linked
Last(s) == s[Len(s)]

\* Where each directory is listed: <<parent, chunk, 0>> for a chunk's own
\* listing, <<parent, chunk, k>> for its k-th stat batch.
Found(p, c, k) == IF k = 0 THEN Chunks[p][c].dirs ELSE Chunks[p][c].stats[k]
Slots == UNION {UNION {{<<p, c, k>> : k \in 0 .. Len(Chunks[p][c].stats)}
                       : c \in 1 .. Len(Chunks[p])} : p \in Entered}
ASSUME /\ Root \in Entered
       /\ Linked \subseteq Park /\ Park \subseteq (Dirs \ Skip) \ {Root}
       /\ \A d \in Entered : Len(Chunks[d]) >= 1
       /\ \A d \in Dirs \ {Root} :
              Cardinality({s \in Slots : d \in Found(s[1], s[2], s[3])}) = 1
       /\ Cap >= 1 /\ N >= 1

RECURSIVE SumStats(_, _)
SumStats(s, i) == IF i > Len(s) THEN 0 ELSE Len(s[i].stats) + SumStats(s, i + 1)
\* The batches of d's entries a whole walk delivers: one per chunk and per stat.
ExpectedBatches(d) == Len(Chunks[d]) + SumStats(Chunks[d], 1)

\* A fixed listing order: the provider's order, here by number.
SortedSeq(S) == CHOOSE s \in [1 .. Cardinality(S) -> S] :
                    \A i, j \in 1 .. Cardinality(S) : i < j => s[i] < s[j]

Job(k, d, c, i) == [kind |-> k, dir |-> d, ci |-> c, si |-> i]
ReadJob(d) == Job("read", d, 0, 0)            \* Job::ReadDir
StatJob(d, c, i) == Job("stat", d, c, i)      \* Job::Stat
NoJob == Job("none", Root, 0, 0)
\* adopt(): a ReadDir job for each subdirectory the walk enters, in order;
\* a link of a folder with more than one hard link waits with no job.
ReadJobs(S) == LET e == SortedSeq((S \ Skip) \ Park) IN [i \in 1 .. Len(e) |-> ReadJob(e[i])]
\* walk_with at a Finished: a ReadDir job for each link the round enters.
EnteredJobs(S) == LET e == SortedSeq(S \ Linked) IN [i \in 1 .. Len(e) |-> ReadJob(e[i])]

Msg(k, d, es, cl) == [kind |-> k, dir |-> d, entries |-> es, closes |-> cl]
BatchMsg(d, es, cl) == Msg("batch", d, es, cl)  \* Event::Batch
CloseMsg(d) == Msg("close", d, {}, TRUE)        \* finish_part's closing Batch
FinishedMsg == Msg("finished", Root, {}, FALSE) \* Event::Finished

\* What the sink sees: "entry" of a directory (ScanEvent::Entry), "batch"
\* where a batch of d's own entries begins, "skipped" and "closed".
Ev(e, d) == [ev |-> e, dir |-> d]
SkippedEvents(s) == [i \in 1 .. 2 * Len(s) |->
                        IF i % 2 = 1 THEN Ev("skipped", s[(i + 1) \div 2])
                                     ELSE Ev("closed", s[i \div 2])]
\* deliver(): the entries, each skipped directory's Skipped and DirClosed,
\* then the batch's own DirClosed when it closes its directory.
Deliver(m) ==
    IF m.kind = "close" THEN << Ev("closed", m.dir) >>
    ELSE LET es == SortedSeq(m.entries)
         IN  << Ev("batch", m.dir) >>
             \o [i \in 1 .. Len(es) |-> Ev("entry", es[i])]
             \o SkippedEvents(SortedSeq(m.entries \cap Skip))
             \o (IF m.closes THEN << Ev("closed", m.dir) >> ELSE << >>)

(* --algorithm walk

\* Each label is one atomic step of the code: at most one operation on
\* shared state (an atomic read-modify-write or store, a channel send or
\* receive, a deque push, pop or steal, a park or an unpark). A step may also
\* do the worker's own bookkeeping, which no other thread can see.

variables
    injector = << >>,                        \* PoolShared::injector
    deque    = [w \in Workers |-> << >>],    \* each worker's Worker::new_lifo()
    idle     = [w \in Workers |-> FALSE],    \* PoolShared::idle
    token    = [w \in Workers |-> FALSE],    \* each worker's Parker token
    stop     = FALSE,                        \* PoolShared::stop
    cancel   = FALSE,                        \* WalkOptions::cancel
    chan     = << >>,                        \* sync_channel(Cap) of Event
    chanOpen = TRUE,                         \* false once shut_down drops the receiver
    pending  = 1,                            \* Walk::pending: the root's read
    parts    = [x \in Dirs |-> 0],           \* Split::parts of each read; 0 before its split
    log      = << Ev("entry", Root) >>,      \* the sink; walk_with delivers the root first
    finishedSent = 0,                        \* Event::Finished sends, for FinishedOnce
    parked   = {},                           \* HardLinks: the links that wait
    rounds   = 0,                            \* walk_with's rounds of HardLinks::resolve
    result   = "running";                    \* walk_with's answer: "ok" or "cancelled"

\* PoolShared::stop: store stop, then wake_workers.
macro StopPool() begin
    stop := TRUE;
    token := [w \in Workers |-> TRUE];
end macro;

\* PoolShared::wake_worker: claim one idle worker by compare-exchange, unpark
\* it. The round-robin cursor (a Relaxed fetch_add) only picks where the scan
\* starts, so any start is possible, taken with the first compare-exchange.
\* Its fence(SeqCst), and worker_loop's after W_idle's store, are no steps:
\* TLC's interleaving is sequentially consistent already (SKILL.md, Scope).
procedure WakeWorker()
variables wstart = 0, woff = 0;
begin
WW_first:
    with s \in Workers do
        if idle[s] then                           \* compare_exchange(true, false)
            idle[s] := FALSE;
            wstart := s;
            goto WW_unpark;
        elsif N = 1 then
            return;
        else
            wstart := s;
            woff := 1;
            goto WW_cas;
        end if;
    end with;
WW_cas:
    if idle[(wstart + woff) % N] then
        idle[(wstart + woff) % N] := FALSE;
        goto WW_unpark;
    elsif woff + 1 = N then
        return;                                   \* no worker was idle
    else
        woff := woff + 1;
        goto WW_cas;
    end if;
WW_unpark:
    token[(wstart + woff) % N] := TRUE;           \* unparkers[idx].unpark()
    return;
end procedure;

\* Walk::send: count the jobs, send the batch, then make the jobs stealable
\* (scheduler::schedule_jobs: push each, then wake one worker).
procedure Send(sbatch, sjobs)
variables sk = 1;
begin
SD_pending:
    if sjobs = << >> then
        await ~chanOpen \/ Len(chan) < Cap;       \* events.send(Event::Batch(batch))
        if chanOpen then
            chan := Append(chan, sbatch);
        else
            StopPool();                           \* is_err(): shared.stop()
        end if;
        return;
    else
        pending := pending + Len(sjobs);          \* pending.fetch_add(jobs.len())
    end if;
SD_send:
    await ~chanOpen \/ Len(chan) < Cap;           \* events.send(Event::Batch(batch))
    if ~chanOpen then
        StopPool();                               \* is_err(): shared.stop(); return
        return;
    else
        chan := Append(chan, sbatch);
    end if;
SD_push:
    deque[self] := Append(deque[self], sjobs[sk]);  \* worker.push(job)
    if sk = Len(sjobs) then
        call WakeWorker();                        \* shared.wake_worker()
        return;
    else
        sk := sk + 1;
        goto SD_push;
    end if;
end procedure;

fair process Worker \in Workers
variables job = NoJob, stolen = FALSE, second = FALSE, ix = 0,
          cur = Root, ci = 1, si = 1, jobs = << >>, split = FALSE, stopped = FALSE;
begin
W_loop:                                           \* worker_loop: while !stop
    if stop then
        goto W_exit;
    else
        second := FALSE;
    end if;
W_injector:                                       \* find_job: the injector first
    if injector /= << >> then
        job := Head(injector);
        injector := Tail(injector);
        stolen := TRUE;
        if second then
            goto W_found;
        else
            call WakeWorker();                    \* a steal wakes one more worker
            goto W_run;
        end if;
    end if;
W_pop:                                            \* then its own newest job
    if deque[self] /= << >> then
        job := Last(deque[self]);
        deque[self] := SubSeq(deque[self], 1, Len(deque[self]) - 1);
        stolen := FALSE;
        if second then
            goto W_found;
        else
            goto W_run;
        end if;
    else
        ix := 0;
    end if;
W_steal:                                          \* then each stealer's oldest, in order
    if deque[ix] /= << >> then
        job := Head(deque[ix]);
        deque[ix] := Tail(deque[ix]);
        stolen := TRUE;
        if second then
            goto W_found;
        else
            call WakeWorker();
            goto W_run;
        end if;
    elsif ix + 1 < N then
        ix := ix + 1;
        goto W_steal;
    elsif ~second then
        goto W_idle;                              \* find_job returned None
    else
        goto W_park;                              \* None again
    end if;
W_idle:
    idle[self] := TRUE;                           \* idle[idx].store(true)
    second := TRUE;
    goto W_injector;                              \* then find_job once more
W_park:                                           \* parker.park()
    await token[self];
    token[self] := FALSE;
W_unidle:
    idle[self] := FALSE;                          \* idle[idx].store(false); continue
    goto W_loop;
W_found:                                          \* the second look found a job
    idle[self] := FALSE;                          \* idle[idx].store(false)
    if stolen then
        call WakeWorker();
        goto W_run;
    else
        goto W_run;
    end if;
W_run:                                            \* Walk::run
    if cancel then
        StopPool();                               \* cancelled: stop, no fetch_sub
        goto W_loop;
    elsif job.kind = "stat" then                  \* Walk::stat: stat, adopt, send
        cur := job.dir;
        parked := parked \cup (Chunks[job.dir][job.ci].stats[job.si] \cap Park);  \* Meet
        call Send(BatchMsg(job.dir, Chunks[job.dir][job.ci].stats[job.si], FALSE),
                  ReadJobs(Chunks[job.dir][job.ci].stats[job.si]));
        goto P_part;
    elsif Len(Chunks[job.dir]) = 1 then           \* read_dir without a flush
        cur := job.dir;
        split := FALSE;
        stopped := FALSE;
        goto R_end;
    else                                          \* read_dir, streamed
        cur := job.dir;
        ci := 1;
        split := FALSE;
        stopped := FALSE;
        goto R_chunk;
    end if;
R_chunk:                                          \* a flush: send_chunk unless stopped
    if stopped \/ cancel then                     \* after a cancel nothing more is sent;
        stopped := TRUE;                          \* read_dir then returns at `if stopped`
        goto W_pend;
    else
        jobs := ReadJobs(Chunks[cur][ci].dirs);   \* adopt()
        parked := parked \cup (Chunks[cur][ci].dirs \cap Park);  \* Meet
        si := 1;
        if Chunks[cur][ci].stats /= << >> then
            goto R_split;
        elsif ci + 1 < Len(Chunks[cur]) then
            ci := ci + 1;
            call Send(BatchMsg(cur, Chunks[cur][ci - 1].dirs, FALSE), jobs);
            goto R_chunk;
        else
            ci := ci + 1;
            call Send(BatchMsg(cur, Chunks[cur][ci - 1].dirs, FALSE), jobs);
            goto R_end;
        end if;
    end if;
R_split:                                          \* split_off(all = false): a stat job
    parts[cur] := IF split THEN parts[cur] + 1 ELSE 2;  \* Split { parts: 1 }, fetch_add(1)
    split := TRUE;
    jobs := Append(jobs, StatJob(cur, ci, si));
    if si < Len(Chunks[cur][ci].stats) then
        si := si + 1;
        goto R_split;
    elsif ci + 1 < Len(Chunks[cur]) then
        ci := ci + 1;
        call Send(BatchMsg(cur, Chunks[cur][ci - 1].dirs, FALSE), jobs);
        goto R_chunk;
    else
        ci := ci + 1;
        call Send(BatchMsg(cur, Chunks[cur][ci - 1].dirs, FALSE), jobs);
        goto R_end;
    end if;
R_end:                                            \* read_dir after the provider returns
    jobs := ReadJobs(Last(Chunks[cur]).dirs);     \* adopt()
    parked := parked \cup (Last(Chunks[cur]).dirs \cap Park);  \* Meet
    si := 1;
    if Last(Chunks[cur]).stats /= << >> then
        goto R_split2;
    elsif split then                              \* closes: split.is_none()
        call Send(BatchMsg(cur, Last(Chunks[cur]).dirs, FALSE), jobs);
        goto P_part;                              \* finish_part: the read's own part
    else
        call Send(BatchMsg(cur, Last(Chunks[cur]).dirs, TRUE), jobs);
        goto W_pend;                              \* dir.release_fd()
    end if;
R_split2:                                         \* split_off(all = true): a stat job
    parts[cur] := IF split THEN parts[cur] + 1 ELSE 2;
    split := TRUE;
    jobs := Append(jobs, StatJob(cur, Len(Chunks[cur]), si));
    if si < Len(Last(Chunks[cur]).stats) then
        si := si + 1;
        goto R_split2;
    else
        call Send(BatchMsg(cur, Last(Chunks[cur]).dirs, FALSE), jobs);
        goto P_part;                              \* finish_part: the read's own part
    end if;
P_part:                                           \* finish_part: fetch_sub(1) == 1 closes
    if parts[cur] = 1 then
        parts[cur] := 0;
        goto P_close;
    else
        parts[cur] := parts[cur] - 1;
        goto W_pend;
    end if;
P_close:
    await ~chanOpen \/ Len(chan) < Cap;           \* events.send(Event::Batch(close))
    if chanOpen then
        chan := Append(chan, CloseMsg(cur));
    else
        StopPool();
    end if;
    goto W_pend;
W_pend:                                           \* run: pending.fetch_sub(1) == 1
    if pending = 1 then
        pending := 0;
        goto W_finished;
    else
        pending := pending - 1;
        goto W_loop;
    end if;
W_finished:
    await ~chanOpen \/ Len(chan) < Cap;           \* events.send(Event::Finished).ok()
    if chanOpen then
        chan := Append(chan, FinishedMsg);
        finishedSent := finishedSent + 1;
    end if;
    goto W_loop;
W_exit:
    skip;
end process;

fair process Main = MainId
variables finished = FALSE, rejobs = << >>;
begin
M_inject:                                         \* pool.inject(Job::ReadDir(root))
    injector := Append(injector, ReadJob(Root));
    call WakeWorker();
M_recv:                                           \* events.recv_timeout(POLL)
    await chan /= << >> \/ cancel \/ \E w \in Workers : pc[w] = "Done";
    if chan /= << >> then
        if Head(chan).kind = "finished" then
            chan := Tail(chan);
            if parked \ Linked = {} then          \* decide() is None, or enters nothing
                log := log \o SkippedEvents(SortedSeq(parked));
                parked := {};
                finished := TRUE;
                goto M_finish;                    \* Ok(Event::Finished) => break true
            else
                goto M_resolve;
            end if;
        else
            log := log \o Deliver(Head(chan));    \* deliver(batch)
            chan := Tail(chan);
        end if;
    elsif \E w \in Workers : pc[w] = "Done" then
        goto M_finish;                            \* a worker exited: break false
    end if;
M_cancel:
    if cancel then
        goto M_finish;
    else
        goto M_recv;
    end if;
M_resolve:
    \* HardLinks::resolve, then the listed links' Skipped and DirClosed (the
    \* sink is main's own), then pending.fetch_add(entered.len()). resolve's
    \* lock and the fetch_add are one step: with pending at 0 no worker holds
    \* a job, so none can meet a link or touch pending until a job is
    \* injected below. Every link that waits is decided at once here: the
    \* code may leave some for a later round, which only adds rounds.
    log := log \o SkippedEvents(SortedSeq(parked \cap Linked));
    pending := pending + Cardinality(parked \ Linked);
    rejobs := EnteredJobs(parked);
    parked := {};
    rounds := rounds + 1;
M_reinject:                                       \* pool.inject(Job::ReadDir(handle))
    injector := Append(injector, Head(rejobs));
    rejobs := Tail(rejobs);
    call WakeWorker();
M_more:
    if rejobs = << >> then
        goto M_cancel;
    else
        goto M_reinject;
    end if;
M_finish:                                         \* pool.finish(): shut_down
    StopPool();
M_drop:                                           \* drop the receiver; queued events go
    chanOpen := FALSE;
    chan := << >>;
M_join:                                           \* join every worker
    await \A w \in Workers : pc[w] = "Done";
    \* finished && !cancel && !out_of_ids: the ids never run out here
    result := IF finished /\ ~cancel THEN "ok" ELSE "cancelled";
end process;

process CtrlC \in CtrlCSet
begin
C_set:
    cancel := TRUE;
end process;

end algorithm; *)
\* BEGIN TRANSLATION
CONSTANT defaultInitValue
VARIABLES injector, deque, idle, token, stop, cancel, chan, chanOpen, pending, 
          parts, log, finishedSent, parked, rounds, result, pc, stack, wstart, 
          woff, sbatch, sjobs, sk, job, stolen, second, ix, cur, ci, si, jobs, 
          split, stopped, finished, rejobs

vars == << injector, deque, idle, token, stop, cancel, chan, chanOpen, 
           pending, parts, log, finishedSent, parked, rounds, result, pc, 
           stack, wstart, woff, sbatch, sjobs, sk, job, stolen, second, ix, 
           cur, ci, si, jobs, split, stopped, finished, rejobs >>

ProcSet == (Workers) \cup {MainId} \cup (CtrlCSet)

Init == (* Global variables *)
        /\ injector = << >>
        /\ deque = [w \in Workers |-> << >>]
        /\ idle = [w \in Workers |-> FALSE]
        /\ token = [w \in Workers |-> FALSE]
        /\ stop = FALSE
        /\ cancel = FALSE
        /\ chan = << >>
        /\ chanOpen = TRUE
        /\ pending = 1
        /\ parts = [x \in Dirs |-> 0]
        /\ log = << Ev("entry", Root) >>
        /\ finishedSent = 0
        /\ parked = {}
        /\ rounds = 0
        /\ result = "running"
        (* Procedure WakeWorker *)
        /\ wstart = [ self \in ProcSet |-> 0]
        /\ woff = [ self \in ProcSet |-> 0]
        (* Procedure Send *)
        /\ sbatch = [ self \in ProcSet |-> defaultInitValue]
        /\ sjobs = [ self \in ProcSet |-> defaultInitValue]
        /\ sk = [ self \in ProcSet |-> 1]
        (* Process Worker *)
        /\ job = [self \in Workers |-> NoJob]
        /\ stolen = [self \in Workers |-> FALSE]
        /\ second = [self \in Workers |-> FALSE]
        /\ ix = [self \in Workers |-> 0]
        /\ cur = [self \in Workers |-> Root]
        /\ ci = [self \in Workers |-> 1]
        /\ si = [self \in Workers |-> 1]
        /\ jobs = [self \in Workers |-> << >>]
        /\ split = [self \in Workers |-> FALSE]
        /\ stopped = [self \in Workers |-> FALSE]
        (* Process Main *)
        /\ finished = FALSE
        /\ rejobs = << >>
        /\ stack = [self \in ProcSet |-> << >>]
        /\ pc = [self \in ProcSet |-> CASE self \in Workers -> "W_loop"
                                        [] self = MainId -> "M_inject"
                                        [] self \in CtrlCSet -> "C_set"]

WW_first(self) == /\ pc[self] = "WW_first"
                  /\ \E s \in Workers:
                       IF idle[s]
                          THEN /\ idle' = [idle EXCEPT ![s] = FALSE]
                               /\ wstart' = [wstart EXCEPT ![self] = s]
                               /\ pc' = [pc EXCEPT ![self] = "WW_unpark"]
                               /\ UNCHANGED << stack, woff >>
                          ELSE /\ IF N = 1
                                     THEN /\ pc' = [pc EXCEPT ![self] = Head(stack[self]).pc]
                                          /\ wstart' = [wstart EXCEPT ![self] = Head(stack[self]).wstart]
                                          /\ woff' = [woff EXCEPT ![self] = Head(stack[self]).woff]
                                          /\ stack' = [stack EXCEPT ![self] = Tail(stack[self])]
                                     ELSE /\ wstart' = [wstart EXCEPT ![self] = s]
                                          /\ woff' = [woff EXCEPT ![self] = 1]
                                          /\ pc' = [pc EXCEPT ![self] = "WW_cas"]
                                          /\ stack' = stack
                               /\ idle' = idle
                  /\ UNCHANGED << injector, deque, token, stop, cancel, chan, 
                                  chanOpen, pending, parts, log, finishedSent, 
                                  parked, rounds, result, sbatch, sjobs, sk, 
                                  job, stolen, second, ix, cur, ci, si, jobs, 
                                  split, stopped, finished, rejobs >>

WW_cas(self) == /\ pc[self] = "WW_cas"
                /\ IF idle[(wstart[self] + woff[self]) % N]
                      THEN /\ idle' = [idle EXCEPT ![(wstart[self] + woff[self]) % N] = FALSE]
                           /\ pc' = [pc EXCEPT ![self] = "WW_unpark"]
                           /\ UNCHANGED << stack, wstart, woff >>
                      ELSE /\ IF woff[self] + 1 = N
                                 THEN /\ pc' = [pc EXCEPT ![self] = Head(stack[self]).pc]
                                      /\ wstart' = [wstart EXCEPT ![self] = Head(stack[self]).wstart]
                                      /\ woff' = [woff EXCEPT ![self] = Head(stack[self]).woff]
                                      /\ stack' = [stack EXCEPT ![self] = Tail(stack[self])]
                                 ELSE /\ woff' = [woff EXCEPT ![self] = woff[self] + 1]
                                      /\ pc' = [pc EXCEPT ![self] = "WW_cas"]
                                      /\ UNCHANGED << stack, wstart >>
                           /\ idle' = idle
                /\ UNCHANGED << injector, deque, token, stop, cancel, chan, 
                                chanOpen, pending, parts, log, finishedSent, 
                                parked, rounds, result, sbatch, sjobs, sk, job, 
                                stolen, second, ix, cur, ci, si, jobs, split, 
                                stopped, finished, rejobs >>

WW_unpark(self) == /\ pc[self] = "WW_unpark"
                   /\ token' = [token EXCEPT ![(wstart[self] + woff[self]) % N] = TRUE]
                   /\ pc' = [pc EXCEPT ![self] = Head(stack[self]).pc]
                   /\ wstart' = [wstart EXCEPT ![self] = Head(stack[self]).wstart]
                   /\ woff' = [woff EXCEPT ![self] = Head(stack[self]).woff]
                   /\ stack' = [stack EXCEPT ![self] = Tail(stack[self])]
                   /\ UNCHANGED << injector, deque, idle, stop, cancel, chan, 
                                   chanOpen, pending, parts, log, finishedSent, 
                                   parked, rounds, result, sbatch, sjobs, sk, 
                                   job, stolen, second, ix, cur, ci, si, jobs, 
                                   split, stopped, finished, rejobs >>

WakeWorker(self) == WW_first(self) \/ WW_cas(self) \/ WW_unpark(self)

SD_pending(self) == /\ pc[self] = "SD_pending"
                    /\ IF sjobs[self] = << >>
                          THEN /\ ~chanOpen \/ Len(chan) < Cap
                               /\ IF chanOpen
                                     THEN /\ chan' = Append(chan, sbatch[self])
                                          /\ UNCHANGED << token, stop >>
                                     ELSE /\ stop' = TRUE
                                          /\ token' = [w \in Workers |-> TRUE]
                                          /\ chan' = chan
                               /\ pc' = [pc EXCEPT ![self] = Head(stack[self]).pc]
                               /\ sk' = [sk EXCEPT ![self] = Head(stack[self]).sk]
                               /\ sbatch' = [sbatch EXCEPT ![self] = Head(stack[self]).sbatch]
                               /\ sjobs' = [sjobs EXCEPT ![self] = Head(stack[self]).sjobs]
                               /\ stack' = [stack EXCEPT ![self] = Tail(stack[self])]
                               /\ UNCHANGED pending
                          ELSE /\ pending' = pending + Len(sjobs[self])
                               /\ pc' = [pc EXCEPT ![self] = "SD_send"]
                               /\ UNCHANGED << token, stop, chan, stack, 
                                               sbatch, sjobs, sk >>
                    /\ UNCHANGED << injector, deque, idle, cancel, chanOpen, 
                                    parts, log, finishedSent, parked, rounds, 
                                    result, wstart, woff, job, stolen, second, 
                                    ix, cur, ci, si, jobs, split, stopped, 
                                    finished, rejobs >>

SD_send(self) == /\ pc[self] = "SD_send"
                 /\ ~chanOpen \/ Len(chan) < Cap
                 /\ IF ~chanOpen
                       THEN /\ stop' = TRUE
                            /\ token' = [w \in Workers |-> TRUE]
                            /\ pc' = [pc EXCEPT ![self] = Head(stack[self]).pc]
                            /\ sk' = [sk EXCEPT ![self] = Head(stack[self]).sk]
                            /\ sbatch' = [sbatch EXCEPT ![self] = Head(stack[self]).sbatch]
                            /\ sjobs' = [sjobs EXCEPT ![self] = Head(stack[self]).sjobs]
                            /\ stack' = [stack EXCEPT ![self] = Tail(stack[self])]
                            /\ chan' = chan
                       ELSE /\ chan' = Append(chan, sbatch[self])
                            /\ pc' = [pc EXCEPT ![self] = "SD_push"]
                            /\ UNCHANGED << token, stop, stack, sbatch, sjobs, 
                                            sk >>
                 /\ UNCHANGED << injector, deque, idle, cancel, chanOpen, 
                                 pending, parts, log, finishedSent, parked, 
                                 rounds, result, wstart, woff, job, stolen, 
                                 second, ix, cur, ci, si, jobs, split, stopped, 
                                 finished, rejobs >>

SD_push(self) == /\ pc[self] = "SD_push"
                 /\ deque' = [deque EXCEPT ![self] = Append(deque[self], sjobs[self][sk[self]])]
                 /\ IF sk[self] = Len(sjobs[self])
                       THEN /\ /\ sk' = [sk EXCEPT ![self] = Head(stack[self]).sk]
                               /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "WakeWorker",
                                                                        pc        |->  Head(stack[self]).pc,
                                                                        wstart    |->  wstart[self],
                                                                        woff      |->  woff[self] ] >>
                                                                    \o Tail(stack[self])]
                            /\ wstart' = [wstart EXCEPT ![self] = 0]
                            /\ woff' = [woff EXCEPT ![self] = 0]
                            /\ pc' = [pc EXCEPT ![self] = "WW_first"]
                       ELSE /\ sk' = [sk EXCEPT ![self] = sk[self] + 1]
                            /\ pc' = [pc EXCEPT ![self] = "SD_push"]
                            /\ UNCHANGED << stack, wstart, woff >>
                 /\ UNCHANGED << injector, idle, token, stop, cancel, chan, 
                                 chanOpen, pending, parts, log, finishedSent, 
                                 parked, rounds, result, sbatch, sjobs, job, 
                                 stolen, second, ix, cur, ci, si, jobs, split, 
                                 stopped, finished, rejobs >>

Send(self) == SD_pending(self) \/ SD_send(self) \/ SD_push(self)

W_loop(self) == /\ pc[self] = "W_loop"
                /\ IF stop
                      THEN /\ pc' = [pc EXCEPT ![self] = "W_exit"]
                           /\ UNCHANGED second
                      ELSE /\ second' = [second EXCEPT ![self] = FALSE]
                           /\ pc' = [pc EXCEPT ![self] = "W_injector"]
                /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                                chan, chanOpen, pending, parts, log, 
                                finishedSent, parked, rounds, result, stack, 
                                wstart, woff, sbatch, sjobs, sk, job, stolen, 
                                ix, cur, ci, si, jobs, split, stopped, 
                                finished, rejobs >>

W_injector(self) == /\ pc[self] = "W_injector"
                    /\ IF injector /= << >>
                          THEN /\ job' = [job EXCEPT ![self] = Head(injector)]
                               /\ injector' = Tail(injector)
                               /\ stolen' = [stolen EXCEPT ![self] = TRUE]
                               /\ IF second[self]
                                     THEN /\ pc' = [pc EXCEPT ![self] = "W_found"]
                                          /\ UNCHANGED << stack, wstart, woff >>
                                     ELSE /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "WakeWorker",
                                                                                   pc        |->  "W_run",
                                                                                   wstart    |->  wstart[self],
                                                                                   woff      |->  woff[self] ] >>
                                                                               \o stack[self]]
                                          /\ wstart' = [wstart EXCEPT ![self] = 0]
                                          /\ woff' = [woff EXCEPT ![self] = 0]
                                          /\ pc' = [pc EXCEPT ![self] = "WW_first"]
                          ELSE /\ pc' = [pc EXCEPT ![self] = "W_pop"]
                               /\ UNCHANGED << injector, stack, wstart, woff, 
                                               job, stolen >>
                    /\ UNCHANGED << deque, idle, token, stop, cancel, chan, 
                                    chanOpen, pending, parts, log, 
                                    finishedSent, parked, rounds, result, 
                                    sbatch, sjobs, sk, second, ix, cur, ci, si, 
                                    jobs, split, stopped, finished, rejobs >>

W_pop(self) == /\ pc[self] = "W_pop"
               /\ IF deque[self] /= << >>
                     THEN /\ job' = [job EXCEPT ![self] = Last(deque[self])]
                          /\ deque' = [deque EXCEPT ![self] = SubSeq(deque[self], 1, Len(deque[self]) - 1)]
                          /\ stolen' = [stolen EXCEPT ![self] = FALSE]
                          /\ IF second[self]
                                THEN /\ pc' = [pc EXCEPT ![self] = "W_found"]
                                ELSE /\ pc' = [pc EXCEPT ![self] = "W_run"]
                          /\ ix' = ix
                     ELSE /\ ix' = [ix EXCEPT ![self] = 0]
                          /\ pc' = [pc EXCEPT ![self] = "W_steal"]
                          /\ UNCHANGED << deque, job, stolen >>
               /\ UNCHANGED << injector, idle, token, stop, cancel, chan, 
                               chanOpen, pending, parts, log, finishedSent, 
                               parked, rounds, result, stack, wstart, woff, 
                               sbatch, sjobs, sk, second, cur, ci, si, jobs, 
                               split, stopped, finished, rejobs >>

W_steal(self) == /\ pc[self] = "W_steal"
                 /\ IF deque[ix[self]] /= << >>
                       THEN /\ job' = [job EXCEPT ![self] = Head(deque[ix[self]])]
                            /\ deque' = [deque EXCEPT ![ix[self]] = Tail(deque[ix[self]])]
                            /\ stolen' = [stolen EXCEPT ![self] = TRUE]
                            /\ IF second[self]
                                  THEN /\ pc' = [pc EXCEPT ![self] = "W_found"]
                                       /\ UNCHANGED << stack, wstart, woff >>
                                  ELSE /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "WakeWorker",
                                                                                pc        |->  "W_run",
                                                                                wstart    |->  wstart[self],
                                                                                woff      |->  woff[self] ] >>
                                                                            \o stack[self]]
                                       /\ wstart' = [wstart EXCEPT ![self] = 0]
                                       /\ woff' = [woff EXCEPT ![self] = 0]
                                       /\ pc' = [pc EXCEPT ![self] = "WW_first"]
                            /\ ix' = ix
                       ELSE /\ IF ix[self] + 1 < N
                                  THEN /\ ix' = [ix EXCEPT ![self] = ix[self] + 1]
                                       /\ pc' = [pc EXCEPT ![self] = "W_steal"]
                                  ELSE /\ IF ~second[self]
                                             THEN /\ pc' = [pc EXCEPT ![self] = "W_idle"]
                                             ELSE /\ pc' = [pc EXCEPT ![self] = "W_park"]
                                       /\ ix' = ix
                            /\ UNCHANGED << deque, stack, wstart, woff, job, 
                                            stolen >>
                 /\ UNCHANGED << injector, idle, token, stop, cancel, chan, 
                                 chanOpen, pending, parts, log, finishedSent, 
                                 parked, rounds, result, sbatch, sjobs, sk, 
                                 second, cur, ci, si, jobs, split, stopped, 
                                 finished, rejobs >>

W_idle(self) == /\ pc[self] = "W_idle"
                /\ idle' = [idle EXCEPT ![self] = TRUE]
                /\ second' = [second EXCEPT ![self] = TRUE]
                /\ pc' = [pc EXCEPT ![self] = "W_injector"]
                /\ UNCHANGED << injector, deque, token, stop, cancel, chan, 
                                chanOpen, pending, parts, log, finishedSent, 
                                parked, rounds, result, stack, wstart, woff, 
                                sbatch, sjobs, sk, job, stolen, ix, cur, ci, 
                                si, jobs, split, stopped, finished, rejobs >>

W_park(self) == /\ pc[self] = "W_park"
                /\ token[self]
                /\ token' = [token EXCEPT ![self] = FALSE]
                /\ pc' = [pc EXCEPT ![self] = "W_unidle"]
                /\ UNCHANGED << injector, deque, idle, stop, cancel, chan, 
                                chanOpen, pending, parts, log, finishedSent, 
                                parked, rounds, result, stack, wstart, woff, 
                                sbatch, sjobs, sk, job, stolen, second, ix, 
                                cur, ci, si, jobs, split, stopped, finished, 
                                rejobs >>

W_unidle(self) == /\ pc[self] = "W_unidle"
                  /\ idle' = [idle EXCEPT ![self] = FALSE]
                  /\ pc' = [pc EXCEPT ![self] = "W_loop"]
                  /\ UNCHANGED << injector, deque, token, stop, cancel, chan, 
                                  chanOpen, pending, parts, log, finishedSent, 
                                  parked, rounds, result, stack, wstart, woff, 
                                  sbatch, sjobs, sk, job, stolen, second, ix, 
                                  cur, ci, si, jobs, split, stopped, finished, 
                                  rejobs >>

W_found(self) == /\ pc[self] = "W_found"
                 /\ idle' = [idle EXCEPT ![self] = FALSE]
                 /\ IF stolen[self]
                       THEN /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "WakeWorker",
                                                                     pc        |->  "W_run",
                                                                     wstart    |->  wstart[self],
                                                                     woff      |->  woff[self] ] >>
                                                                 \o stack[self]]
                            /\ wstart' = [wstart EXCEPT ![self] = 0]
                            /\ woff' = [woff EXCEPT ![self] = 0]
                            /\ pc' = [pc EXCEPT ![self] = "WW_first"]
                       ELSE /\ pc' = [pc EXCEPT ![self] = "W_run"]
                            /\ UNCHANGED << stack, wstart, woff >>
                 /\ UNCHANGED << injector, deque, token, stop, cancel, chan, 
                                 chanOpen, pending, parts, log, finishedSent, 
                                 parked, rounds, result, sbatch, sjobs, sk, 
                                 job, stolen, second, ix, cur, ci, si, jobs, 
                                 split, stopped, finished, rejobs >>

W_run(self) == /\ pc[self] = "W_run"
               /\ IF cancel
                     THEN /\ stop' = TRUE
                          /\ token' = [w \in Workers |-> TRUE]
                          /\ pc' = [pc EXCEPT ![self] = "W_loop"]
                          /\ UNCHANGED << parked, stack, sbatch, sjobs, sk, 
                                          cur, ci, split, stopped >>
                     ELSE /\ IF job[self].kind = "stat"
                                THEN /\ cur' = [cur EXCEPT ![self] = job[self].dir]
                                     /\ parked' = (parked \cup (Chunks[job[self].dir][job[self].ci].stats[job[self].si] \cap Park))
                                     /\ /\ sbatch' = [sbatch EXCEPT ![self] = BatchMsg(job[self].dir, Chunks[job[self].dir][job[self].ci].stats[job[self].si], FALSE)]
                                        /\ sjobs' = [sjobs EXCEPT ![self] = ReadJobs(Chunks[job[self].dir][job[self].ci].stats[job[self].si])]
                                        /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "Send",
                                                                                 pc        |->  "P_part",
                                                                                 sk        |->  sk[self],
                                                                                 sbatch    |->  sbatch[self],
                                                                                 sjobs     |->  sjobs[self] ] >>
                                                                             \o stack[self]]
                                     /\ sk' = [sk EXCEPT ![self] = 1]
                                     /\ pc' = [pc EXCEPT ![self] = "SD_pending"]
                                     /\ UNCHANGED << ci, split, stopped >>
                                ELSE /\ IF Len(Chunks[job[self].dir]) = 1
                                           THEN /\ cur' = [cur EXCEPT ![self] = job[self].dir]
                                                /\ split' = [split EXCEPT ![self] = FALSE]
                                                /\ stopped' = [stopped EXCEPT ![self] = FALSE]
                                                /\ pc' = [pc EXCEPT ![self] = "R_end"]
                                                /\ ci' = ci
                                           ELSE /\ cur' = [cur EXCEPT ![self] = job[self].dir]
                                                /\ ci' = [ci EXCEPT ![self] = 1]
                                                /\ split' = [split EXCEPT ![self] = FALSE]
                                                /\ stopped' = [stopped EXCEPT ![self] = FALSE]
                                                /\ pc' = [pc EXCEPT ![self] = "R_chunk"]
                                     /\ UNCHANGED << parked, stack, sbatch, 
                                                     sjobs, sk >>
                          /\ UNCHANGED << token, stop >>
               /\ UNCHANGED << injector, deque, idle, cancel, chan, chanOpen, 
                               pending, parts, log, finishedSent, rounds, 
                               result, wstart, woff, job, stolen, second, ix, 
                               si, jobs, finished, rejobs >>

R_chunk(self) == /\ pc[self] = "R_chunk"
                 /\ IF stopped[self] \/ cancel
                       THEN /\ stopped' = [stopped EXCEPT ![self] = TRUE]
                            /\ pc' = [pc EXCEPT ![self] = "W_pend"]
                            /\ UNCHANGED << parked, stack, sbatch, sjobs, sk, 
                                            ci, si, jobs >>
                       ELSE /\ jobs' = [jobs EXCEPT ![self] = ReadJobs(Chunks[cur[self]][ci[self]].dirs)]
                            /\ parked' = (parked \cup (Chunks[cur[self]][ci[self]].dirs \cap Park))
                            /\ si' = [si EXCEPT ![self] = 1]
                            /\ IF Chunks[cur[self]][ci[self]].stats /= << >>
                                  THEN /\ pc' = [pc EXCEPT ![self] = "R_split"]
                                       /\ UNCHANGED << stack, sbatch, sjobs, 
                                                       sk, ci >>
                                  ELSE /\ IF ci[self] + 1 < Len(Chunks[cur[self]])
                                             THEN /\ ci' = [ci EXCEPT ![self] = ci[self] + 1]
                                                  /\ /\ sbatch' = [sbatch EXCEPT ![self] = BatchMsg(cur[self], Chunks[cur[self]][ci'[self] - 1].dirs, FALSE)]
                                                     /\ sjobs' = [sjobs EXCEPT ![self] = jobs'[self]]
                                                     /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "Send",
                                                                                              pc        |->  "R_chunk",
                                                                                              sk        |->  sk[self],
                                                                                              sbatch    |->  sbatch[self],
                                                                                              sjobs     |->  sjobs[self] ] >>
                                                                                          \o stack[self]]
                                                  /\ sk' = [sk EXCEPT ![self] = 1]
                                                  /\ pc' = [pc EXCEPT ![self] = "SD_pending"]
                                             ELSE /\ ci' = [ci EXCEPT ![self] = ci[self] + 1]
                                                  /\ /\ sbatch' = [sbatch EXCEPT ![self] = BatchMsg(cur[self], Chunks[cur[self]][ci'[self] - 1].dirs, FALSE)]
                                                     /\ sjobs' = [sjobs EXCEPT ![self] = jobs'[self]]
                                                     /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "Send",
                                                                                              pc        |->  "R_end",
                                                                                              sk        |->  sk[self],
                                                                                              sbatch    |->  sbatch[self],
                                                                                              sjobs     |->  sjobs[self] ] >>
                                                                                          \o stack[self]]
                                                  /\ sk' = [sk EXCEPT ![self] = 1]
                                                  /\ pc' = [pc EXCEPT ![self] = "SD_pending"]
                            /\ UNCHANGED stopped
                 /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                                 chan, chanOpen, pending, parts, log, 
                                 finishedSent, rounds, result, wstart, woff, 
                                 job, stolen, second, ix, cur, split, finished, 
                                 rejobs >>

R_split(self) == /\ pc[self] = "R_split"
                 /\ parts' = [parts EXCEPT ![cur[self]] = IF split[self] THEN parts[cur[self]] + 1 ELSE 2]
                 /\ split' = [split EXCEPT ![self] = TRUE]
                 /\ jobs' = [jobs EXCEPT ![self] = Append(jobs[self], StatJob(cur[self], ci[self], si[self]))]
                 /\ IF si[self] < Len(Chunks[cur[self]][ci[self]].stats)
                       THEN /\ si' = [si EXCEPT ![self] = si[self] + 1]
                            /\ pc' = [pc EXCEPT ![self] = "R_split"]
                            /\ UNCHANGED << stack, sbatch, sjobs, sk, ci >>
                       ELSE /\ IF ci[self] + 1 < Len(Chunks[cur[self]])
                                  THEN /\ ci' = [ci EXCEPT ![self] = ci[self] + 1]
                                       /\ /\ sbatch' = [sbatch EXCEPT ![self] = BatchMsg(cur[self], Chunks[cur[self]][ci'[self] - 1].dirs, FALSE)]
                                          /\ sjobs' = [sjobs EXCEPT ![self] = jobs'[self]]
                                          /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "Send",
                                                                                   pc        |->  "R_chunk",
                                                                                   sk        |->  sk[self],
                                                                                   sbatch    |->  sbatch[self],
                                                                                   sjobs     |->  sjobs[self] ] >>
                                                                               \o stack[self]]
                                       /\ sk' = [sk EXCEPT ![self] = 1]
                                       /\ pc' = [pc EXCEPT ![self] = "SD_pending"]
                                  ELSE /\ ci' = [ci EXCEPT ![self] = ci[self] + 1]
                                       /\ /\ sbatch' = [sbatch EXCEPT ![self] = BatchMsg(cur[self], Chunks[cur[self]][ci'[self] - 1].dirs, FALSE)]
                                          /\ sjobs' = [sjobs EXCEPT ![self] = jobs'[self]]
                                          /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "Send",
                                                                                   pc        |->  "R_end",
                                                                                   sk        |->  sk[self],
                                                                                   sbatch    |->  sbatch[self],
                                                                                   sjobs     |->  sjobs[self] ] >>
                                                                               \o stack[self]]
                                       /\ sk' = [sk EXCEPT ![self] = 1]
                                       /\ pc' = [pc EXCEPT ![self] = "SD_pending"]
                            /\ si' = si
                 /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                                 chan, chanOpen, pending, log, finishedSent, 
                                 parked, rounds, result, wstart, woff, job, 
                                 stolen, second, ix, cur, stopped, finished, 
                                 rejobs >>

R_end(self) == /\ pc[self] = "R_end"
               /\ jobs' = [jobs EXCEPT ![self] = ReadJobs(Last(Chunks[cur[self]]).dirs)]
               /\ parked' = (parked \cup (Last(Chunks[cur[self]]).dirs \cap Park))
               /\ si' = [si EXCEPT ![self] = 1]
               /\ IF Last(Chunks[cur[self]]).stats /= << >>
                     THEN /\ pc' = [pc EXCEPT ![self] = "R_split2"]
                          /\ UNCHANGED << stack, sbatch, sjobs, sk >>
                     ELSE /\ IF split[self]
                                THEN /\ /\ sbatch' = [sbatch EXCEPT ![self] = BatchMsg(cur[self], Last(Chunks[cur[self]]).dirs, FALSE)]
                                        /\ sjobs' = [sjobs EXCEPT ![self] = jobs'[self]]
                                        /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "Send",
                                                                                 pc        |->  "P_part",
                                                                                 sk        |->  sk[self],
                                                                                 sbatch    |->  sbatch[self],
                                                                                 sjobs     |->  sjobs[self] ] >>
                                                                             \o stack[self]]
                                     /\ sk' = [sk EXCEPT ![self] = 1]
                                     /\ pc' = [pc EXCEPT ![self] = "SD_pending"]
                                ELSE /\ /\ sbatch' = [sbatch EXCEPT ![self] = BatchMsg(cur[self], Last(Chunks[cur[self]]).dirs, TRUE)]
                                        /\ sjobs' = [sjobs EXCEPT ![self] = jobs'[self]]
                                        /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "Send",
                                                                                 pc        |->  "W_pend",
                                                                                 sk        |->  sk[self],
                                                                                 sbatch    |->  sbatch[self],
                                                                                 sjobs     |->  sjobs[self] ] >>
                                                                             \o stack[self]]
                                     /\ sk' = [sk EXCEPT ![self] = 1]
                                     /\ pc' = [pc EXCEPT ![self] = "SD_pending"]
               /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                               chan, chanOpen, pending, parts, log, 
                               finishedSent, rounds, result, wstart, woff, job, 
                               stolen, second, ix, cur, ci, split, stopped, 
                               finished, rejobs >>

R_split2(self) == /\ pc[self] = "R_split2"
                  /\ parts' = [parts EXCEPT ![cur[self]] = IF split[self] THEN parts[cur[self]] + 1 ELSE 2]
                  /\ split' = [split EXCEPT ![self] = TRUE]
                  /\ jobs' = [jobs EXCEPT ![self] = Append(jobs[self], StatJob(cur[self], Len(Chunks[cur[self]]), si[self]))]
                  /\ IF si[self] < Len(Last(Chunks[cur[self]]).stats)
                        THEN /\ si' = [si EXCEPT ![self] = si[self] + 1]
                             /\ pc' = [pc EXCEPT ![self] = "R_split2"]
                             /\ UNCHANGED << stack, sbatch, sjobs, sk >>
                        ELSE /\ /\ sbatch' = [sbatch EXCEPT ![self] = BatchMsg(cur[self], Last(Chunks[cur[self]]).dirs, FALSE)]
                                /\ sjobs' = [sjobs EXCEPT ![self] = jobs'[self]]
                                /\ stack' = [stack EXCEPT ![self] = << [ procedure |->  "Send",
                                                                         pc        |->  "P_part",
                                                                         sk        |->  sk[self],
                                                                         sbatch    |->  sbatch[self],
                                                                         sjobs     |->  sjobs[self] ] >>
                                                                     \o stack[self]]
                             /\ sk' = [sk EXCEPT ![self] = 1]
                             /\ pc' = [pc EXCEPT ![self] = "SD_pending"]
                             /\ si' = si
                  /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                                  chan, chanOpen, pending, log, finishedSent, 
                                  parked, rounds, result, wstart, woff, job, 
                                  stolen, second, ix, cur, ci, stopped, 
                                  finished, rejobs >>

P_part(self) == /\ pc[self] = "P_part"
                /\ IF parts[cur[self]] = 1
                      THEN /\ parts' = [parts EXCEPT ![cur[self]] = 0]
                           /\ pc' = [pc EXCEPT ![self] = "P_close"]
                      ELSE /\ parts' = [parts EXCEPT ![cur[self]] = parts[cur[self]] - 1]
                           /\ pc' = [pc EXCEPT ![self] = "W_pend"]
                /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                                chan, chanOpen, pending, log, finishedSent, 
                                parked, rounds, result, stack, wstart, woff, 
                                sbatch, sjobs, sk, job, stolen, second, ix, 
                                cur, ci, si, jobs, split, stopped, finished, 
                                rejobs >>

P_close(self) == /\ pc[self] = "P_close"
                 /\ ~chanOpen \/ Len(chan) < Cap
                 /\ IF chanOpen
                       THEN /\ chan' = Append(chan, CloseMsg(cur[self]))
                            /\ UNCHANGED << token, stop >>
                       ELSE /\ stop' = TRUE
                            /\ token' = [w \in Workers |-> TRUE]
                            /\ chan' = chan
                 /\ pc' = [pc EXCEPT ![self] = "W_pend"]
                 /\ UNCHANGED << injector, deque, idle, cancel, chanOpen, 
                                 pending, parts, log, finishedSent, parked, 
                                 rounds, result, stack, wstart, woff, sbatch, 
                                 sjobs, sk, job, stolen, second, ix, cur, ci, 
                                 si, jobs, split, stopped, finished, rejobs >>

W_pend(self) == /\ pc[self] = "W_pend"
                /\ IF pending = 1
                      THEN /\ pending' = 0
                           /\ pc' = [pc EXCEPT ![self] = "W_finished"]
                      ELSE /\ pending' = pending - 1
                           /\ pc' = [pc EXCEPT ![self] = "W_loop"]
                /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                                chan, chanOpen, parts, log, finishedSent, 
                                parked, rounds, result, stack, wstart, woff, 
                                sbatch, sjobs, sk, job, stolen, second, ix, 
                                cur, ci, si, jobs, split, stopped, finished, 
                                rejobs >>

W_finished(self) == /\ pc[self] = "W_finished"
                    /\ ~chanOpen \/ Len(chan) < Cap
                    /\ IF chanOpen
                          THEN /\ chan' = Append(chan, FinishedMsg)
                               /\ finishedSent' = finishedSent + 1
                          ELSE /\ TRUE
                               /\ UNCHANGED << chan, finishedSent >>
                    /\ pc' = [pc EXCEPT ![self] = "W_loop"]
                    /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                                    chanOpen, pending, parts, log, parked, 
                                    rounds, result, stack, wstart, woff, 
                                    sbatch, sjobs, sk, job, stolen, second, ix, 
                                    cur, ci, si, jobs, split, stopped, 
                                    finished, rejobs >>

W_exit(self) == /\ pc[self] = "W_exit"
                /\ TRUE
                /\ pc' = [pc EXCEPT ![self] = "Done"]
                /\ UNCHANGED << injector, deque, idle, token, stop, cancel, 
                                chan, chanOpen, pending, parts, log, 
                                finishedSent, parked, rounds, result, stack, 
                                wstart, woff, sbatch, sjobs, sk, job, stolen, 
                                second, ix, cur, ci, si, jobs, split, stopped, 
                                finished, rejobs >>

Worker(self) == W_loop(self) \/ W_injector(self) \/ W_pop(self)
                   \/ W_steal(self) \/ W_idle(self) \/ W_park(self)
                   \/ W_unidle(self) \/ W_found(self) \/ W_run(self)
                   \/ R_chunk(self) \/ R_split(self) \/ R_end(self)
                   \/ R_split2(self) \/ P_part(self) \/ P_close(self)
                   \/ W_pend(self) \/ W_finished(self) \/ W_exit(self)

M_inject == /\ pc[MainId] = "M_inject"
            /\ injector' = Append(injector, ReadJob(Root))
            /\ stack' = [stack EXCEPT ![MainId] = << [ procedure |->  "WakeWorker",
                                                       pc        |->  "M_recv",
                                                       wstart    |->  wstart[MainId],
                                                       woff      |->  woff[MainId] ] >>
                                                   \o stack[MainId]]
            /\ wstart' = [wstart EXCEPT ![MainId] = 0]
            /\ woff' = [woff EXCEPT ![MainId] = 0]
            /\ pc' = [pc EXCEPT ![MainId] = "WW_first"]
            /\ UNCHANGED << deque, idle, token, stop, cancel, chan, chanOpen, 
                            pending, parts, log, finishedSent, parked, rounds, 
                            result, sbatch, sjobs, sk, job, stolen, second, ix, 
                            cur, ci, si, jobs, split, stopped, finished, 
                            rejobs >>

M_recv == /\ pc[MainId] = "M_recv"
          /\ chan /= << >> \/ cancel \/ \E w \in Workers : pc[w] = "Done"
          /\ IF chan /= << >>
                THEN /\ IF Head(chan).kind = "finished"
                           THEN /\ chan' = Tail(chan)
                                /\ IF parked \ Linked = {}
                                      THEN /\ log' = log \o SkippedEvents(SortedSeq(parked))
                                           /\ parked' = {}
                                           /\ finished' = TRUE
                                           /\ pc' = [pc EXCEPT ![MainId] = "M_finish"]
                                      ELSE /\ pc' = [pc EXCEPT ![MainId] = "M_resolve"]
                                           /\ UNCHANGED << log, parked, 
                                                           finished >>
                           ELSE /\ log' = log \o Deliver(Head(chan))
                                /\ chan' = Tail(chan)
                                /\ pc' = [pc EXCEPT ![MainId] = "M_cancel"]
                                /\ UNCHANGED << parked, finished >>
                ELSE /\ IF \E w \in Workers : pc[w] = "Done"
                           THEN /\ pc' = [pc EXCEPT ![MainId] = "M_finish"]
                           ELSE /\ pc' = [pc EXCEPT ![MainId] = "M_cancel"]
                     /\ UNCHANGED << chan, log, parked, finished >>
          /\ UNCHANGED << injector, deque, idle, token, stop, cancel, chanOpen, 
                          pending, parts, finishedSent, rounds, result, stack, 
                          wstart, woff, sbatch, sjobs, sk, job, stolen, second, 
                          ix, cur, ci, si, jobs, split, stopped, rejobs >>

M_cancel == /\ pc[MainId] = "M_cancel"
            /\ IF cancel
                  THEN /\ pc' = [pc EXCEPT ![MainId] = "M_finish"]
                  ELSE /\ pc' = [pc EXCEPT ![MainId] = "M_recv"]
            /\ UNCHANGED << injector, deque, idle, token, stop, cancel, chan, 
                            chanOpen, pending, parts, log, finishedSent, 
                            parked, rounds, result, stack, wstart, woff, 
                            sbatch, sjobs, sk, job, stolen, second, ix, cur, 
                            ci, si, jobs, split, stopped, finished, rejobs >>

M_resolve == /\ pc[MainId] = "M_resolve"
             /\ log' = log \o SkippedEvents(SortedSeq(parked \cap Linked))
             /\ pending' = pending + Cardinality(parked \ Linked)
             /\ rejobs' = EnteredJobs(parked)
             /\ parked' = {}
             /\ rounds' = rounds + 1
             /\ pc' = [pc EXCEPT ![MainId] = "M_reinject"]
             /\ UNCHANGED << injector, deque, idle, token, stop, cancel, chan, 
                             chanOpen, parts, finishedSent, result, stack, 
                             wstart, woff, sbatch, sjobs, sk, job, stolen, 
                             second, ix, cur, ci, si, jobs, split, stopped, 
                             finished >>

M_reinject == /\ pc[MainId] = "M_reinject"
              /\ injector' = Append(injector, Head(rejobs))
              /\ rejobs' = Tail(rejobs)
              /\ stack' = [stack EXCEPT ![MainId] = << [ procedure |->  "WakeWorker",
                                                         pc        |->  "M_more",
                                                         wstart    |->  wstart[MainId],
                                                         woff      |->  woff[MainId] ] >>
                                                     \o stack[MainId]]
              /\ wstart' = [wstart EXCEPT ![MainId] = 0]
              /\ woff' = [woff EXCEPT ![MainId] = 0]
              /\ pc' = [pc EXCEPT ![MainId] = "WW_first"]
              /\ UNCHANGED << deque, idle, token, stop, cancel, chan, chanOpen, 
                              pending, parts, log, finishedSent, parked, 
                              rounds, result, sbatch, sjobs, sk, job, stolen, 
                              second, ix, cur, ci, si, jobs, split, stopped, 
                              finished >>

M_more == /\ pc[MainId] = "M_more"
          /\ IF rejobs = << >>
                THEN /\ pc' = [pc EXCEPT ![MainId] = "M_cancel"]
                ELSE /\ pc' = [pc EXCEPT ![MainId] = "M_reinject"]
          /\ UNCHANGED << injector, deque, idle, token, stop, cancel, chan, 
                          chanOpen, pending, parts, log, finishedSent, parked, 
                          rounds, result, stack, wstart, woff, sbatch, sjobs, 
                          sk, job, stolen, second, ix, cur, ci, si, jobs, 
                          split, stopped, finished, rejobs >>

M_finish == /\ pc[MainId] = "M_finish"
            /\ stop' = TRUE
            /\ token' = [w \in Workers |-> TRUE]
            /\ pc' = [pc EXCEPT ![MainId] = "M_drop"]
            /\ UNCHANGED << injector, deque, idle, cancel, chan, chanOpen, 
                            pending, parts, log, finishedSent, parked, rounds, 
                            result, stack, wstart, woff, sbatch, sjobs, sk, 
                            job, stolen, second, ix, cur, ci, si, jobs, split, 
                            stopped, finished, rejobs >>

M_drop == /\ pc[MainId] = "M_drop"
          /\ chanOpen' = FALSE
          /\ chan' = << >>
          /\ pc' = [pc EXCEPT ![MainId] = "M_join"]
          /\ UNCHANGED << injector, deque, idle, token, stop, cancel, pending, 
                          parts, log, finishedSent, parked, rounds, result, 
                          stack, wstart, woff, sbatch, sjobs, sk, job, stolen, 
                          second, ix, cur, ci, si, jobs, split, stopped, 
                          finished, rejobs >>

M_join == /\ pc[MainId] = "M_join"
          /\ \A w \in Workers : pc[w] = "Done"
          /\ result' = (IF finished /\ ~cancel THEN "ok" ELSE "cancelled")
          /\ pc' = [pc EXCEPT ![MainId] = "Done"]
          /\ UNCHANGED << injector, deque, idle, token, stop, cancel, chan, 
                          chanOpen, pending, parts, log, finishedSent, parked, 
                          rounds, stack, wstart, woff, sbatch, sjobs, sk, job, 
                          stolen, second, ix, cur, ci, si, jobs, split, 
                          stopped, finished, rejobs >>

Main == M_inject \/ M_recv \/ M_cancel \/ M_resolve \/ M_reinject \/ M_more
           \/ M_finish \/ M_drop \/ M_join

C_set(self) == /\ pc[self] = "C_set"
               /\ cancel' = TRUE
               /\ pc' = [pc EXCEPT ![self] = "Done"]
               /\ UNCHANGED << injector, deque, idle, token, stop, chan, 
                               chanOpen, pending, parts, log, finishedSent, 
                               parked, rounds, result, stack, wstart, woff, 
                               sbatch, sjobs, sk, job, stolen, second, ix, cur, 
                               ci, si, jobs, split, stopped, finished, rejobs >>

CtrlC(self) == C_set(self)

(* Allow infinite stuttering to prevent deadlock on termination. *)
Terminating == /\ \A self \in ProcSet: pc[self] = "Done"
               /\ UNCHANGED vars

Next == Main
           \/ (\E self \in ProcSet: WakeWorker(self) \/ Send(self))
           \/ (\E self \in Workers: Worker(self))
           \/ (\E self \in CtrlCSet: CtrlC(self))
           \/ Terminating

Spec == /\ Init /\ [][Next]_vars
        /\ \A self \in Workers : WF_vars(Worker(self)) /\ WF_vars(WakeWorker(self)) /\ WF_vars(Send(self))
        /\ WF_vars(Main) /\ WF_vars(WakeWorker(MainId))

Termination == <>(\A self \in ProcSet: pc[self] = "Done")

\* END TRANSLATION


-----------------------------------------------------------------------------
(* The properties.  Each holds in every state TLC reaches.                 *)

TypeOK == /\ Len(chan) <= Cap
          /\ pending \in Nat
          /\ \A x \in Dirs : parts[x] \in Nat
          /\ parked \subseteq Park
          /\ rounds \in Nat

\* A directory's batches, Skipped and DirClosed come after its own entry.
\* (walk_with delivers the root's entry before the pool starts: log's first.)
ParentFirst ==
    \A i \in 1 .. Len(log) :
        log[i].ev /= "entry" => \E j \in 1 .. (i - 1) : log[j] = Ev("entry", log[i].dir)

\* Nothing of a directory comes after its DirClosed, and it closes once.
ClosedLast ==
    \A i, j \in 1 .. Len(log) :
        (i < j /\ log[i].ev = "closed") => log[j].dir /= log[i].dir

\* Each directory's entry is delivered once.
EntryOnce ==
    \A i, j \in 1 .. Len(log) :
        (i < j /\ log[i].ev = "entry") => log[j] /= log[i]

\* Event::Finished is sent at most once a round: once, and once again after
\* each round of hard-linked folders the walk reads.
FinishedOnce == finishedSent <= rounds + 1

\* A walk that returns Ok delivered every directory's close and every batch.
Complete ==
    result = "ok" =>
        /\ \A x \in Dirs : \E i \in 1 .. Len(log) : log[i] = Ev("closed", x)
        /\ \A x \in Entered :
               Cardinality({i \in 1 .. Len(log) : log[i] = Ev("batch", x)})
                   = ExpectedBatches(x)

\* The walk always ends: Ok, or Cancelled once cancel is set.
WalkEnds == <>(result /= "running")
=============================================================================
