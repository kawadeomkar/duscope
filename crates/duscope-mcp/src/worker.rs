//! The worker: one thread that runs the tool calls one at a time, in the
//! order they came, while the reader thread goes on reading.
//!
//! The reader answers `ping`, `server/discover` and `tools/list` itself, at
//! once, whatever a call is doing, and reads `notifications/cancelled`.
//! Every other request waits in one FIFO queue: a `tools/call` waits for the
//! calls before it, and so does the answer to any other request
//! (`initialize`, a method there is none of), so those requests are answered
//! in the order they came. The reader also answers at once, ahead of the
//! answers queued, a line it refuses (one that is not JSON, holds more than
//! [`MAX_MESSAGE_BYTES`](crate::transport::MAX_MESSAGE_BYTES),
//! [`jsonrpc::MAX_MESSAGE_VALUES`] or [`jsonrpc::MAX_MESSAGE_OBJECTS`], or is
//! no valid request: `jsonrpc` not `"2.0"`, `method` not a string), with its
//! id when the line holds one it can read, and a request the queue cannot
//! hold ([`jsonrpc::SERVER_BUSY`]): those answers can overtake answers owed
//! to earlier calls. Indexes are immutable snapshots opened read-only, so a
//! call reads without locking anything; two `duscope_scan` calls of one root
//! run one after the other, and the second finds the first's scan under its
//! `max_age`.
//!
//! A call's verb runs on a thread of its own while the worker watches it:
//!
//! - **Progress.** Every [`Timing::progress_every`] (two seconds), a call
//!   whose request named a `progressToken` is sent the entries its verb has
//!   counted so far ([`crate::progress`]): the entries a scan's walk has
//!   read.
//! - **Deadline.** A call still running at its tool's deadline
//!   ([`Tool::deadline`](crate::tools::Tool::deadline): [`SCAN_DEADLINE`]
//!   for `duscope_scan`, [`DEADLINE`] for the others) is answered
//!   `deadline_exceeded`, with `isError: true`, and its cancellation flag is
//!   set, which stops a scan's walk within one directory per walk worker. A
//!   verb that returns after its deadline has passed is answered the same
//!   way; one that returned before it is answered with its result, however
//!   late the worker sees it return (busy sending the call's progress to a
//!   client slow to read it): lateness is judged where the verb ends, on its
//!   own thread. The clock starts before the call's arguments are checked, which
//!   the call's thread does first: binding a path to the roots and finding a
//!   saved scan read the file system. `duscope_query`'s statement has the sandbox's own 5-second
//!   deadline, which its verb answers `sql_timeout`, as the command line
//!   does; the 30 seconds stand behind it.
//! - **A statement still running.** A `duscope_query` statement answered at
//!   its deadline can run on after that, for up to minutes, holding the
//!   memory it took, and `SQLite`'s memory limit is the process's, shared
//!   by every verb. So a call's verb runs only once that statement has
//!   ended ([`Runner::settled`]), and the call waits for it within its own
//!   deadline: one still waiting then is answered `deadline_exceeded`,
//!   saying it did not run, and never runs. A waiting call stops waiting as
//!   a running call stops: when it is cancelled, past its deadline, or its
//!   client has gone.
//! - **Cancellation.** `notifications/cancelled` naming a queued call takes
//!   it out of the queue; naming the running call, it sets the same flag,
//!   which `SIGINT` sets for a scan run from a shell. Either way the request
//!   gets no response, as the protocol asks.
//!
//! The verbs that read saved scans have no point at which to stop, so one
//! cancelled or past its deadline runs to its end and its result is
//! dropped. The next call starts only once the last call's verb has
//! returned, so no two verbs ever run at once.
//!
//! A verb that changes what it cannot take back (`clean` acting for
//! `duscope_delete`) first claims the call's point of no return
//! ([`CallSignals::commit`]), and the deadline, a cancellation and an
//! abandoned client each claim the call's stop; the call takes whichever
//! comes first, and never both. A call stopped first moves nothing: its
//! verb finds it stopped and acts on nothing. A call committed first runs
//! to its end and is always answered with its verb's result, after its
//! deadline too: the deadline does not answer it `deadline_exceeded`, and a
//! cancellation of it is ignored, as the protocol allows for a request that
//! can no longer be cancelled. `duscope_scan`'s save has its point of no
//! return as the scan's index takes its name ([`CallSignals::commit_with`]): a stop
//! that comes while it saves tells it to stop and waits for it, and stops
//! the call if the save stopped before the rename; after the rename the
//! call is committed, and the stop ignored. A verb that has returned before
//! its deadline can no longer be stopped either.
//!
//! When the input ends, the worker answers the calls already received, then
//! stops. A client whose input has ended may have gone, so from then on
//! none of those calls may pass its point of no return: the running call,
//! unless it is past it already, and each call still queued find their
//! call stopped when they reach it, act on nothing, and are answered with
//! what their verbs did; a call that never reaches one, a dry run or a
//! read, is answered as before. A scan still saves its index, which takes
//! nothing back. A call waiting for a statement still
//! running waits on, within its deadline, as a running call runs on.
//!
//! Once a write to the client has failed, from any thread, nothing more
//! can reach it: the worker starts no request still queued, dropping
//! each unanswered, and a running call whose progress cannot be sent is
//! cancelled, as is the running call when the reader stops on the failure
//! (or meets the end of the input after it), unless it is past its point of
//! no return. The worker stops once the running call's verb has returned.
//!
//! The queue is bounded, so that a client cannot fill the server's memory
//! while a call runs: at most [`MAX_QUEUED_REQUESTS`] requests wait, holding
//! at most [`MAX_QUEUED_BYTES`] between them once parsed, by what each is
//! measured to hold: its parameters and both copies of its id, or its answer
//! and its id. A request past either is not queued and never runs: the
//! reader answers it at once with
//! [`jsonrpc::SERVER_BUSY`], ahead of the requests waiting, and goes on
//! reading, since a client's cancellations arrive on the same stream. A
//! request the worker takes at once waits for nothing and is taken whatever
//! it holds.
//!
//! A panic ends the process in a release build, which aborts on one
//! (DEV-87): nothing unwinds, so neither the worker's answer to a verb that
//! panicked nor the internal error a dropped responder sends is ever written.
//! The binary's panic hook calls [`answer_before_abort`] first, in that build
//! alone. The running call is stopped, unless it is past its point of no
//! return, and answered `-32603`, which says, for a call past that point,
//! that some of what it asked for may be done, and says whose the panic
//! was: its verb's, the server's, or that of a statement an earlier call
//! left running while the call waited for it; then each request queued
//! behind it is answered in order, one the reader answered with that answer
//! and a call `-32603`, since it never runs. The hook waits on no lock for
//! more than a moment, since the thread that panicked may hold it: a response
//! whose lock stays held is not sent, and once a response cannot be written,
//! none after it is. A request read once the queue has been answered, or the
//! one the reader was handling if it panicked, gets no answer. Where panics
//! unwind, as in the tests, the server survives a verb's panic: the call is
//! answered `-32603`, saying the same of a call past its point of no return,
//! and the next one runs.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::mem;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock, RwLockReadGuard, TryLockError, Weak,
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use duscope_core::query::sql::{MAX_TIMEOUT, STATEMENT_THREAD};
use log::{debug, info, warn};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use crate::discover::ServerConfig;
use crate::jsonrpc::{self, Id, Request, RpcError};
use crate::progress::{self, PROGRESS, PROGRESS_EVERY, Reporter};
use crate::roots::{Refusal, Roots};
use crate::server::{self, Revision, Tools};
use crate::tools::{CallResult, Context, Prepared, Runner};
use crate::transport::{Responder, lock_briefly};

/// How long a tool call may run unless its tool says otherwise: 30 seconds.
pub const DEADLINE: Duration = Duration::from_secs(30);

/// How long `duscope_scan` may run: 10 minutes.
pub const SCAN_DEADLINE: Duration = Duration::from_secs(10 * 60);

/// How many requests may wait behind the running one: 64. More is a client
/// that does not wait for its answers: a model's parallel tool calls are
/// far fewer.
pub const MAX_QUEUED_REQUESTS: usize = 64;

/// How much memory the requests waiting may hold between them, once parsed:
/// 32 MiB. Counted parsed, not as read: a line of small JSON objects takes
/// up to about 95 times its length in memory.
pub const MAX_QUEUED_BYTES: usize = 32 * 1024 * 1024;

/// The entries of one node of the `BTreeMap` behind a JSON object.
const MAP_NODE_ENTRIES: usize = 11;

/// The fewest entries such a node holds, the root aside, in a map that only
/// grows, as a parsed object does: a split leaves five on either side.
const MAP_NODE_FEWEST_ENTRIES: usize = 5;

/// The smallest block the allocator hands out, which a short string takes.
const SMALLEST_ALLOCATION: usize = 16;

/// The worker thread's name, which panics and debuggers show.
pub const WORKER_THREAD: &str = "duscope-mcp-worker";

/// The name of the thread a call's verb runs on.
pub const CALL_THREAD: &str = "duscope-mcp-call";

/// The shortest progress interval: a shorter one would keep the worker
/// spinning.
const MIN_PROGRESS_EVERY: Duration = Duration::from_millis(1);

/// How often a call waiting for what an earlier call left running looks
/// whether it was stopped.
const SETTLE_EVERY: Duration = Duration::from_millis(10);

/// When a running call reports its progress, and how long a call may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// How often a running call sends its progress: [`PROGRESS_EVERY`].
    pub progress_every: Duration,
    /// Every tool's deadline, in place of its own; `None`, as the server
    /// runs, keeps each tool's. The tests shorten it.
    pub deadline: Option<Duration>,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            progress_every: PROGRESS_EVERY,
            deadline: None,
        }
    }
}

/// What a running call shares with its verb.
#[derive(Debug, Clone, Default)]
pub struct CallSignals {
    /// Set when the call is cancelled or runs past its deadline: a scan's
    /// walk polls it before each directory and each entry it matches
    /// against the excludes, and stops; a verb reading a saved scan, before
    /// each glob it matches (`duscope_core::live::cancelled`), and matches
    /// no more.
    pub cancel: Arc<AtomicBool>,
    /// The entries the verb has counted so far, which the call's progress
    /// reports: a scan adds each entry its walk reads.
    pub entries: Arc<AtomicU64>,
    /// Where the call stands against its point of no return: [`RUNNING`],
    /// [`COMMITTED`], [`STOPPED`] or [`RETURNED`], each change claimed by
    /// one compare-and-swap so that the verb and the worker cannot both win.
    stage: Arc<AtomicU8>,
    /// Held while a save runs ([`CallSignals::commit_with`]), for a stop
    /// that comes meanwhile to wait on.
    saving: Arc<Mutex<()>>,
    /// Whether a save runs, under its own lock, as are the claims of a
    /// stop, of a save and of a returned verb: a stop that finds a save
    /// running sets `cancel`, which the save polls, and the save clears it
    /// again under this lock if it claims the point of no return, so that
    /// no committed call is left with the flag set.
    in_save: Arc<Mutex<bool>>,
    /// The roots the call's paths were bound to, set for a call the
    /// registry runs ([`CallSignals::bound`]): its verb reads the path it is
    /// given as bound, never resolving it again, reads only the saved scans
    /// the roots show, and reads the tree itself through descriptors.
    /// `None` for a verb run as from a shell.
    pub roots: Option<Roots>,
}

/// The worker of the server this process runs, for [`answer_before_abort`]:
/// the last one started. The binary runs one server; the tests start many.
static SERVING: Mutex<Weak<Shared>> = Mutex::new(Weak::new());

/// A call neither committed nor stopped.
const RUNNING: u8 = 0;
/// A call whose verb has passed its point of no return.
const COMMITTED: u8 = 1;
/// A call cancelled, past its deadline, or whose client has gone, its
/// `cancel` flag set; or a call that was running or queued when the input
/// ended, the flag not set ([`CallSignals::forbid_commit`]): it runs on,
/// but may not pass a point of no return ([`CallSignals::commit`]), while a
/// save still saves ([`CallSignals::commit_with`]).
const STOPPED: u8 = 2;
/// A call whose verb returned before its deadline: answered with its
/// result, however long the worker takes to see it.
const RETURNED: u8 = 3;

/// A call whose verb has yet to begin.
const READY: u8 = 0;
/// A call whose verb waits for what an earlier call left running.
const WAITING: u8 = 1;
/// A call whose verb has begun.
const BEGUN: u8 = 2;
/// A call whose verb never runs: its deadline came while it waited.
const NEVER: u8 = 3;

impl CallSignals {
    /// The call's signals, shared with these, for its verb to run bound to
    /// `roots`.
    #[must_use]
    pub fn bound(&self, roots: &Roots) -> CallSignals {
        CallSignals {
            roots: Some(roots.clone()),
            ..self.clone()
        }
    }

    /// Claims the call's point of no return, for a verb about to change
    /// what it cannot take back: true when the call is committed, now or
    /// before, and is then answered with the verb's result whatever comes
    /// after; false when the call was stopped first (cancelled, past its
    /// deadline, its client gone), or the input has ended, and the verb must
    /// change nothing.
    pub fn commit(&self) -> bool {
        self.claim(&[RUNNING], COMMITTED) == COMMITTED
    }

    /// Runs `save`, a step whose last act gives what it made its name (a
    /// scan's index, renamed into place), with the flag it polls to stop
    /// before that act, the call's `cancel`: the call's point of no return
    /// is that act. Once `save` returns `Ok` the call is committed, and is
    /// answered with its verb's result whatever comes after; the end of the
    /// input does not forbid it, since a save takes nothing back. A stop of
    /// the call that comes while `save` runs sets the flag and waits for
    /// `save` to end: it stops the call only when `save` failed, or stopped
    /// before that act; else the call is committed, its flag cleared, and
    /// the stop ignored. A call stopped before `save` begins hands it the
    /// flag set.
    pub fn commit_with<T, E>(
        &self,
        save: impl FnOnce(&Arc<AtomicBool>) -> Result<T, E>,
    ) -> Result<T, E> {
        let saving = lock(&self.saving);
        let stopped = {
            let mut in_save = lock(&self.in_save);
            *in_save = true;
            self.cancel.load(Ordering::Relaxed)
        };
        let saved = save(&self.cancel);
        let mut in_save = lock(&self.in_save);
        *in_save = false;
        // A save that failed leaves the flag set by a stop that came
        // meanwhile, and that stop the call: its verb cannot claim its result
        // first ([`CallSignals::claim_unstopped`]).
        if saved.is_ok() && !stopped {
            // The flag set now was set by a stop that came during the save
            // and waits for it: the call is committed, and the stop ignored.
            self.cancel.store(false, Ordering::Relaxed);
            self.claim_unstopped(COMMITTED);
        }
        drop(in_save);
        drop(saving);
        saved
    }

    /// Whether the call's verb has passed its point of no return.
    pub fn committed(&self) -> bool {
        self.stage.load(Ordering::Acquire) == COMMITTED
    }

    /// Whether the call is answered with its verb's result whenever its
    /// verb returns: committed, or returned before its deadline.
    fn final_result(&self) -> bool {
        matches!(self.stage.load(Ordering::Acquire), COMMITTED | RETURNED)
    }

    /// Stops the call unless its verb has passed its point of no return or
    /// returned, setting [`cancel`](CallSignals::cancel): true when the call
    /// is stopped, now or before; false when it runs to its end, or has
    /// ended, and is answered with its result. A save under way is told to
    /// stop, and waited for ([`CallSignals::commit_with`]).
    pub(crate) fn stop(&self) -> bool {
        let in_save = lock(&self.in_save);
        if !*in_save {
            return self.stop_held();
        }
        self.cancel.store(true, Ordering::Relaxed);
        drop(in_save);
        let saving = lock(&self.saving);
        let in_save = lock(&self.in_save);
        let stopped = self.stop_held();
        drop(in_save);
        drop(saving);
        stopped
    }

    /// [`CallSignals::stop`], for the panic hook, which waits neither on a
    /// save under way nor on a lock for more than a moment: whether the call
    /// may be past its point of no return, committed or with a save under
    /// way (or a lock held), which is told to stop but may give its file its
    /// name all the same.
    fn stop_before_abort(&self) -> bool {
        let in_save = match lock_briefly(&self.in_save) {
            Ok(in_save) => in_save,
            Err(TryLockError::Poisoned(in_save)) => in_save.into_inner(),
            Err(TryLockError::WouldBlock) => {
                self.cancel.store(true, Ordering::Relaxed);
                return true;
            }
        };
        if *in_save {
            self.cancel.store(true, Ordering::Relaxed);
            return true;
        }
        !self.stop_held() && self.committed()
    }

    /// Stops the call, its caller holding `in_save`: whether it is stopped.
    fn stop_held(&self) -> bool {
        let stopped = self.claim(&[RUNNING], STOPPED) == STOPPED;
        if stopped {
            self.cancel.store(true, Ordering::Relaxed);
        }
        stopped
    }

    /// Stops the call's point of no return, not the call: its verb runs on,
    /// and the call is answered with its result, but a [`commit`] now fails
    /// and the verb changes nothing; a save still saves. True when the call
    /// can no longer commit; false when it is committed, and runs to its
    /// end, or its verb has returned.
    ///
    /// [`commit`]: CallSignals::commit
    fn forbid_commit(&self) -> bool {
        !matches!(self.claim(&[RUNNING], STOPPED), COMMITTED | RETURNED)
    }

    /// The call's verb has returned before its deadline: from now on the
    /// call cannot be stopped, and is answered with its result.
    fn returned(&self) {
        let in_save = lock(&self.in_save);
        self.claim_unstopped(RETURNED);
        drop(in_save);
    }

    /// Moves the call to `to` unless it was stopped, its caller holding
    /// `in_save`: from running, or from the stop the end of its input put it
    /// at, which leaves its `cancel` flag unset; a stop sets it under that
    /// lock.
    fn claim_unstopped(&self, to: u8) {
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        self.claim(&[RUNNING, STOPPED], to);
    }

    /// Moves the call from any of `from` to `to`, by one compare-and-swap:
    /// the stage the call is at now, `to` when this claim or an earlier one
    /// won.
    fn claim(&self, from: &[u8], to: u8) -> u8 {
        let mut now = self.stage.load(Ordering::Acquire);
        while from.contains(&now) {
            match self
                .stage
                .compare_exchange(now, to, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return to,
                Err(stage) => now = stage,
            }
        }
        now
    }
}

/// A request waiting its turn.
enum Job {
    /// A request the reader has answered, whose answer waits for the
    /// requests before it.
    Answer(Responder, Result<Box<RawValue>, RpcError>),
    /// A tool call.
    Call(Arc<Call>),
}

impl Job {
    /// Roughly what the job holds in memory: a call's parsed params and
    /// its id, twice ([`Call::bytes`]); an answer and the id of its
    /// responder.
    fn bytes(&self) -> usize {
        match self {
            Job::Answer(responder, outcome) => {
                let answer = match outcome {
                    Ok(result) => result.get().len(),
                    Err(error) => error.message.len() + error.data.as_ref().map_or(0, held_bytes),
                };
                answer.saturating_add(held_by_id(responder.id()))
            }
            Job::Call(call) => call.bytes,
        }
    }

    /// Whether a write to the client has failed, so that the job's answer
    /// could not reach it. A cancelled call owes none.
    fn output_failed(&self) -> bool {
        match self {
            Job::Answer(responder, _) => responder.output_failed(),
            Job::Call(call) => call
                .responder()
                .as_ref()
                .is_some_and(Responder::output_failed),
        }
    }

    /// Ends the job unanswered, without starting it.
    fn drop_unanswered(self) {
        match self {
            Job::Answer(responder, _) => {
                debug!("dropped the answer to request {}", responder.id());
                responder.abandon();
            }
            Job::Call(call) => {
                debug!("dropped tools/call {} before it ran", call.id);
                // Never run, so never committed: it stops.
                call.cancel();
            }
        }
    }
}

/// A `tools/call`: the request, how it is answered, and what its verb
/// shares with the worker.
struct Call {
    id: Id,
    /// The request's params, read while the call runs and freed once its
    /// verb returns ([`Call::free_params`]): before a finished call's answer
    /// is written, after the answer of one answered at its deadline.
    params: Option<RwLock<Map<String, Value>>>,
    /// Roughly what `params` holds in memory ([`held_bytes`]) and the two
    /// copies of the id, this one and the one in the responder.
    bytes: usize,
    revision: Revision,
    /// `None` once the call is answered, or abandoned for a cancellation.
    responder: Mutex<Option<Responder>>,
    signals: CallSignals,
    /// Where the call's verb stands: [`READY`], [`WAITING`], [`BEGUN`] or
    /// [`NEVER`], each change claimed by one compare-and-swap, so that a
    /// verb that begins as its deadline comes is told it ran, and one that
    /// waited all the while, that it did not.
    verb: AtomicU8,
}

impl Call {
    fn responder(&self) -> MutexGuard<'_, Option<Responder>> {
        lock(&self.responder)
    }

    /// Whether the call still owes a response.
    fn is_open(&self) -> bool {
        self.responder().is_some()
    }

    /// The call's verb waits for what an earlier call left running.
    fn waits(&self) {
        // Only the call's own thread leaves READY.
        let _ = self
            .verb
            .compare_exchange(READY, WAITING, Ordering::AcqRel, Ordering::Acquire);
    }

    /// Claims the start of the call's verb: whether it may begin, which it
    /// may unless its deadline came first while it waited
    /// ([`Call::never_ran`]).
    fn begin(&self) -> bool {
        [READY, WAITING].into_iter().any(|from| {
            self.verb
                .compare_exchange(from, BEGUN, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        })
    }

    /// For the call's deadline: whether its verb waited for what an earlier
    /// call left running all the while, and now never runs. One that began
    /// first ran, and one that found nothing to wait for is told it ran
    /// past its deadline, as before.
    fn never_ran(&self) -> bool {
        self.verb
            .compare_exchange(WAITING, NEVER, Ordering::AcqRel, Ordering::Acquire)
            .map_or_else(|now| now == NEVER, |_| true)
    }

    /// Whether the call's verb has begun.
    fn began(&self) -> bool {
        self.verb.load(Ordering::Acquire) == BEGUN
    }

    /// The tool the request names, for the panic hook: "the tool" while
    /// the params are being freed, which it does not wait for.
    fn tool(&self) -> String {
        let named = |params: &Map<String, Value>| {
            params
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let name = self
            .params
            .as_ref()
            .and_then(|params| match params.try_read() {
                Ok(params) => named(&params),
                Err(TryLockError::Poisoned(params)) => named(&params.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            });
        name.unwrap_or_else(|| "the tool".to_owned())
    }

    /// The request's params, to read while the call runs.
    fn read_params(&self) -> Option<RwLockReadGuard<'_, Map<String, Value>>> {
        self.params
            .as_ref()
            .map(|params| params.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Frees the request's params once its verb has returned, before the
    /// answer of a call that finished is written: a client that sends its
    /// next request once it reads that answer would otherwise have it read
    /// while these are still being freed, and the server hold both at once.
    /// A call answered `deadline_exceeded` is answered first, by `watch`,
    /// while its verb still reads them; they are freed once it returns.
    fn free_params(&self) {
        if let Some(params) = &self.params {
            // Taken under the lock, freed past it.
            let held = mem::take(&mut *params.write().unwrap_or_else(PoisonError::into_inner));
            drop(held);
        }
    }

    /// For the panic hook: the response, if the call still owes one, taken
    /// with the call stopped, unless its verb is past its point of no return
    /// (`true` beside the response then), so that a verb still running acts
    /// on nothing once its call is answered. `Err` while the response's lock
    /// stays held.
    fn take_before_abort(&self) -> Result<Option<(Responder, bool)>, ()> {
        let mut owed = match lock_briefly(&self.responder) {
            Ok(owed) => owed,
            Err(TryLockError::Poisoned(owed)) => owed.into_inner(),
            Err(TryLockError::WouldBlock) => return Err(()),
        };
        Ok(owed
            .take()
            .map(|responder| (responder, self.signals.stop_before_abort())))
    }

    /// Ends the call without a response and tells its verb to stop, unless
    /// its verb is past its point of no return: whether it stopped. The
    /// response is held while the call is stopped, so a verb that stops can
    /// no longer have it answered; a committed call keeps it, to be
    /// answered with its result.
    fn cancel(&self) -> bool {
        let mut owed = self.responder();
        if !self.signals.stop() {
            return false;
        }
        if let Some(responder) = owed.take() {
            responder.abandon();
        }
        true
    }
}

/// The queue and the worker's state, under one lock.
#[derive(Default)]
struct State {
    queue: VecDeque<Job>,
    /// What the jobs in `queue` hold between them ([`Job::bytes`]).
    queued_bytes: usize,
    /// The call the worker is running, for a cancellation to find.
    running: Option<Arc<Call>>,
    /// Whether the worker is busy with a job taken from the queue.
    busy: bool,
    /// No more jobs come: the worker stops once the queue is empty.
    closed: bool,
}

impl State {
    /// Whether a request holding `bytes` may join the queue: one the worker
    /// takes at once waits for nothing, and any other must fit the limits.
    fn admits(&self, bytes: usize) -> bool {
        (self.queue.is_empty() && !self.busy)
            || (self.queue.len() < MAX_QUEUED_REQUESTS
                && self.queued_bytes.saturating_add(bytes) <= MAX_QUEUED_BYTES)
    }

    fn push(&mut self, job: Job) {
        self.queued_bytes = self.queued_bytes.saturating_add(job.bytes());
        self.queue.push_back(job);
    }

    fn pop(&mut self) -> Option<Job> {
        let job = self.queue.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(job.bytes());
        Some(job)
    }

    /// The job at `at`, out of the queue.
    fn remove(&mut self, at: usize) -> Option<Job> {
        let job = self.queue.remove(at)?;
        self.queued_bytes = self.queued_bytes.saturating_sub(job.bytes());
        Some(job)
    }

    /// Every job in the queue, which is left empty.
    fn take_all(&mut self) -> Vec<Job> {
        self.queued_bytes = 0;
        self.queue.drain(..).collect()
    }
}

/// Roughly what `value` holds in memory beyond its own slot: a string's
/// bytes, an array's slots, an object's nodes, and the same of what they
/// hold. It walks the value once, recursing as deep as the value nests: a
/// request's parameters were read by [`jsonrpc::parse`], whose reader is
/// `serde_json`'s, refusing a line that nests past its depth limit of 128,
/// and which reads every key as a plain string, `serde_json`'s `RawValue`
/// key included, so no string is read as JSON a second time with a depth
/// of its own; the recursion is bounded by that limit.
fn held_bytes(value: &Value) -> usize {
    match value {
        Value::String(text) => block(text.capacity()),
        Value::Array(items) => items.iter().fold(
            block(items.capacity().saturating_mul(size_of::<Value>())),
            |held, item| held.saturating_add(held_bytes(item)),
        ),
        Value::Object(fields) => held_by_fields(fields),
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
    }
}

/// What the allocator gives a block of `bytes`: at least its smallest.
fn block(bytes: usize) -> usize {
    if bytes == 0 {
        0
    } else {
        bytes.max(SMALLEST_ALLOCATION)
    }
}

/// [`held_bytes`] of an object: its nodes, its keys and what its values hold.
fn held_by_fields(fields: &Map<String, Value>) -> usize {
    fields
        .iter()
        .fold(map_node_bytes(fields.len()), |held, (key, value)| {
            held.saturating_add(key.capacity().max(SMALLEST_ALLOCATION))
                .saturating_add(held_bytes(value))
        })
}

/// The most the nodes of the `BTreeMap` behind an object of `entries` entries
/// can take: the client chooses the order of its keys, and so how full the
/// nodes are left. Up to [`MAP_NODE_ENTRIES`] entries are one leaf. Past
/// that, every node but the root holds at least [`MAP_NODE_FEWEST_ENTRIES`]
/// entries and `leaves - 1` entries sit in the branches, which bounds the
/// leaves; the branches hold those `leaves - 1` entries, the root at least
/// one of them and the others at least the fewest, which bounds the branches.
fn map_node_bytes(entries: usize) -> usize {
    let slot = size_of::<String>() + size_of::<Value>();
    let leaf = slot * MAP_NODE_ENTRIES + SMALLEST_ALLOCATION;
    let branch = leaf + (MAP_NODE_ENTRIES + 1) * size_of::<usize>();
    if entries <= MAP_NODE_ENTRIES {
        return if entries == 0 { 0 } else { leaf };
    }
    let leaves = entries.saturating_add(1) / (MAP_NODE_FEWEST_ENTRIES + 1);
    let branches = leaves.saturating_add(MAP_NODE_FEWEST_ENTRIES - 2) / MAP_NODE_FEWEST_ENTRIES;
    leaves
        .saturating_mul(leaf)
        .saturating_add(branches.saturating_mul(branch))
}

/// What a request's id holds in memory beyond its own slot: a string's
/// bytes. A message of 1 MiB can be nearly all id.
fn held_by_id(id: &Id) -> usize {
    match id {
        Id::String(text) => block(text.capacity()),
        Id::Number(_) => 0,
    }
}

/// The error a request past the queue's limits is answered with.
fn server_busy() -> RpcError {
    RpcError::new(
        jsonrpc::SERVER_BUSY,
        format!(
            "the server is busy: at most {MAX_QUEUED_REQUESTS} requests, holding {} MiB, may \
             wait behind the running call; send this one again once some are answered",
            MAX_QUEUED_BYTES / (1024 * 1024)
        ),
    )
    .with_data(json!({
        "max_queued_requests": MAX_QUEUED_REQUESTS,
        "max_queued_bytes": MAX_QUEUED_BYTES,
    }))
}

struct Shared {
    state: Mutex<State>,
    /// Signalled when a job is queued or the queue is closed.
    wake: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// [`answer_before_abort`], for this worker.
    fn answer_before_abort(&self) {
        let mut state = match lock_briefly(&self.state) {
            Ok(state) => state,
            Err(TryLockError::Poisoned(state)) => state.into_inner(),
            Err(TryLockError::WouldBlock) => {
                warn!("the MCP worker's queue stayed locked: its requests go unanswered");
                return;
            }
        };
        // Held to the end, so that nothing joins the queue while it is
        // answered.
        let running = state.running.clone();
        let queued = state.take_all();
        let panicking = thread::current();
        let mut owed: Vec<(Responder, Result<Box<RawValue>, RpcError>)> = Vec::new();
        if let Some(call) = running {
            match call.take_before_abort() {
                Ok(Some((responder, committed))) => {
                    let tool = call.tool();
                    // A statement is the running verb's once it has begun:
                    // it began only once no earlier one was left running.
                    let subject = match panicking.name() {
                        Some(CALL_THREAD) => format!("{tool}'s verb panicked"),
                        Some(STATEMENT_THREAD) if call.began() => {
                            format!("{tool}'s verb panicked")
                        }
                        Some(STATEMENT_THREAD) => format!(
                            "a statement an earlier duscope_query call left running panicked \
                             before {tool} ran"
                        ),
                        _ if call.began() => format!("the server panicked while {tool} ran"),
                        _ => format!("the server panicked before {tool} ran"),
                    };
                    let message =
                        format!("{}; the server is stopping", panicked(&subject, committed));
                    owed.push((responder, Err(RpcError::internal(message))));
                }
                Ok(None) => debug!("request {} was answered already", call.id),
                Err(()) => warn!(
                    "request {}'s response stayed locked: it goes unanswered",
                    call.id
                ),
            }
        }
        for job in queued {
            match job {
                Job::Answer(responder, outcome) => owed.push((responder, outcome)),
                Job::Call(call) => match call.take_before_abort() {
                    Ok(Some((responder, _))) => {
                        let message = format!(
                            "the server is stopping after a panic: {} did not run",
                            call.tool()
                        );
                        owed.push((responder, Err(RpcError::internal(message))));
                    }
                    Ok(None) => debug!("request {} was cancelled", call.id),
                    Err(()) => warn!(
                        "request {}'s response stayed locked: it goes unanswered",
                        call.id
                    ),
                },
            }
        }
        let mut owed = owed.into_iter();
        for (responder, outcome) in owed.by_ref() {
            let id = responder.id().clone();
            if let Err(e) = responder.respond_before_abort(outcome) {
                warn!("could not answer request {id} before the server stops: {e}");
                break;
            }
        }
        // Nothing more can be written, so nothing more is tried: a responder
        // dropped unanswered would wait for the output.
        for (responder, _) in owed {
            responder.abandon();
        }
        drop(state);
    }
}

/// Answers what the server this process runs still owes, for the panic hook
/// of a build that aborts on a panic, before the process ends: the running
/// call `-32603`, then each request queued behind it, in order (the
/// module's documentation says how). It waits on no lock for more than a
/// moment, and does nothing when no server runs. A build that unwinds must
/// not call it: there the server survives the panic and the queued requests
/// are answered as usual.
pub fn answer_before_abort() {
    let serving = match lock_briefly(&SERVING) {
        Ok(serving) => serving.upgrade(),
        Err(TryLockError::Poisoned(serving)) => serving.into_inner().upgrade(),
        Err(TryLockError::WouldBlock) => None,
    };
    if let Some(shared) = serving {
        shared.answer_before_abort();
    }
}

/// What the worker runs a call with.
struct Setup {
    tools: Arc<Tools>,
    config: ServerConfig,
    timing: Timing,
}

/// The worker thread and its queue.
pub(crate) struct Worker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl fmt::Debug for Worker {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.shared.state();
        f.debug_struct("Worker")
            .field("queued", &state.queue.len())
            .field("queued_bytes", &state.queued_bytes)
            .field("busy", &state.busy)
            .field("closed", &state.closed)
            .finish_non_exhaustive()
    }
}

impl Worker {
    /// Starts the worker thread, which runs calls with `tools`, answers in
    /// the revisions `config` describes, and reports and times calls as
    /// `timing` says.
    pub(crate) fn start(
        tools: Arc<Tools>,
        config: ServerConfig,
        timing: Timing,
    ) -> io::Result<Worker> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        });
        let setup = Setup {
            tools,
            config,
            timing,
        };
        *lock(&SERVING) = Arc::downgrade(&shared);
        let worker_shared = Arc::clone(&shared);
        let thread = thread::Builder::new()
            .name(WORKER_THREAD.to_owned())
            .spawn(move || work(&worker_shared, &setup))?;
        Ok(Worker {
            shared,
            thread: Some(thread),
        })
    }

    /// Queues the tool call `request`, which speaks `revision`, behind the
    /// requests before it; past the queue's limits it is answered
    /// [`jsonrpc::SERVER_BUSY`] at once, and never runs.
    pub(crate) fn call(&self, request: Request, revision: Revision, responder: Responder) {
        // The id is held twice: by the call and by its responder.
        let bytes = request
            .params
            .as_ref()
            .map_or(0, held_by_fields)
            .saturating_add(held_by_id(&request.id).saturating_mul(2));
        let mut state = self.shared.state();
        if !state.admits(bytes) {
            drop(state);
            refuse_busy(responder);
            return;
        }
        let call = Arc::new(Call {
            id: request.id,
            params: request.params.map(RwLock::new),
            bytes,
            revision,
            responder: Mutex::new(Some(responder)),
            signals: CallSignals::default(),
            verb: AtomicU8::new(READY),
        });
        let ahead = state.queue.len() + usize::from(state.busy);
        debug!("queued tools/call {} behind {ahead}", call.id);
        state.push(Job::Call(call));
        drop(state);
        self.shared.wake.notify_one();
    }

    /// Sends a request's answer, `outcome`, now when nothing is ahead of it
    /// in the queue, else once the requests ahead have been answered; past
    /// the queue's limits it is answered [`jsonrpc::SERVER_BUSY`] at once
    /// instead. Whether `outcome` was sent or queued: false when refused.
    pub(crate) fn answer(
        &self,
        responder: Responder,
        outcome: Result<Box<RawValue>, RpcError>,
    ) -> bool {
        let mut state = self.shared.state();
        if state.queue.is_empty() && !state.busy {
            // Only the reader queues, and the reader is here: nothing can
            // come ahead of this answer before it is sent.
            drop(state);
            send(responder, outcome);
            return true;
        }
        let job = Job::Answer(responder, outcome);
        if !state.admits(job.bytes()) {
            drop(state);
            if let Job::Answer(responder, _) = job {
                refuse_busy(responder);
            }
            return false;
        }
        if let Job::Answer(responder, _) = &job {
            debug!(
                "request {} waits for the requests before it",
                responder.id()
            );
        }
        state.push(job);
        drop(state);
        self.shared.wake.notify_one();
        true
    }

    /// Cancels the call `id` names: a queued one leaves the queue, the
    /// running one is told to stop; neither is answered. Whether `id` named a
    /// call that stopped: the running call past its point of no return does
    /// not, and is answered with its result.
    pub(crate) fn cancel(&self, id: &Id) -> bool {
        let mut state = self.shared.state();
        let queued = state
            .queue
            .iter()
            .position(|job| matches!(job, Job::Call(call) if call.id == *id));
        if let Some(Job::Call(call)) = queued.and_then(|at| state.remove(at)) {
            drop(state);
            debug!("request {id} leaves the queue");
            call.cancel();
            return true;
        }
        if let Some(call) = state.running.clone().filter(|call| call.id == *id) {
            drop(state);
            if call.cancel() {
                debug!("request {id} is told to stop");
                return true;
            }
            info!(
                "request {id} is past its point of no return, or its verb has returned: the \
                 cancellation is ignored, and the call is answered with its result"
            );
        }
        false
    }

    /// Answers the requests already queued, then stops the worker thread.
    /// The client's input has ended, so it may have gone: neither the
    /// running call nor a queued one may pass a point of no return from now
    /// on ([`CallSignals::commit`]), and a verb that tries acts on nothing;
    /// a save still saves ([`CallSignals::commit_with`]). Each is still run
    /// and answered; the running call past its point of no return runs to
    /// its end.
    pub(crate) fn finish(mut self) {
        let state = self.shared.state();
        let queued = state.queue.iter().filter_map(|job| match job {
            Job::Call(call) => Some(call),
            Job::Answer(..) => None,
        });
        for call in state.running.iter().chain(queued) {
            if !call.signals.forbid_commit() {
                debug!(
                    "request {} is past its point of no return: it runs to its end",
                    call.id
                );
            }
        }
        drop(state);
        debug!("the input ended: no call left may pass its point of no return");
        self.stop();
    }

    /// Drops the queued requests unanswered, cancels the running call
    /// unless it is past its point of no return, and stops the worker
    /// thread once its verb has returned.
    pub(crate) fn abort(mut self) {
        let mut state = self.shared.state();
        state.closed = true;
        let dropped = state.take_all();
        let running = state.running.clone();
        drop(state);
        for job in dropped {
            job.drop_unanswered();
        }
        if let Some(call) = running
            && !call.cancel()
        {
            debug!(
                "request {} is past its point of no return: it runs to its end",
                call.id
            );
        }
        self.stop();
    }

    /// Closes the queue and waits for the worker thread, which first
    /// answers what is left in it.
    fn stop(&mut self) {
        self.shared.state().closed = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            warn!("the MCP worker thread panicked");
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The worker thread: takes each job in turn until the queue is closed and
/// empty. Once a write to the client has failed, it starts none: each is
/// dropped unanswered.
fn work(shared: &Shared, setup: &Setup) {
    loop {
        let job = {
            let mut state = shared.state();
            loop {
                if let Some(job) = state.pop() {
                    if let Job::Call(call) = &job {
                        state.running = Some(Arc::clone(call));
                    }
                    state.busy = true;
                    break job;
                }
                if state.closed {
                    return;
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        match job {
            job if job.output_failed() => job.drop_unanswered(),
            Job::Answer(responder, outcome) => send(responder, outcome),
            Job::Call(call) => setup.run(&call),
        }
        let mut state = shared.state();
        state.running = None;
        state.busy = false;
    }
}

impl Setup {
    /// Runs `call`'s verb on a thread of its own, watches it, and answers
    /// the call, unless it was cancelled. Its params are freed once the
    /// verb returns: before a finished call's answer, and after the answer
    /// of a call answered at its deadline, which `watch` writes.
    fn run(&self, call: &Call) {
        if !call.is_open() {
            debug!("request {} was cancelled before it ran", call.id);
            return;
        }
        let params = call.read_params();
        let result = self.result(call, params.as_deref());
        drop(params);
        call.free_params();
        if let Some(result) = result {
            self.answer(call, result);
        }
    }

    /// Runs `call`'s verb, `params` its request's params, and watches it:
    /// the result to answer the call with; `None` once it is answered, or
    /// owes no answer.
    fn result(
        &self,
        call: &Call,
        params: Option<&Map<String, Value>>,
    ) -> Option<Result<CallResult, RpcError>> {
        let context = Context {
            roots: &self.tools.roots,
            index_dir: &self.tools.index_dir,
        };
        let prepared = match self.tools.registry.prepare(params, &context) {
            Ok(prepared) => prepared,
            Err(error) => return Some(Err(error)),
        };
        let deadline = self
            .timing
            .deadline
            .unwrap_or_else(|| prepared.tool().deadline());
        let started = Instant::now();
        // A deadline past what an instant can hold is none.
        let due = started.checked_add(deadline);
        let runner = self.tools.runner.as_ref();
        let (done, verb_done) = mpsc::channel::<()>();
        thread::scope(|scope| {
            let prepared = &prepared;
            let spawned = thread::Builder::new()
                .name(CALL_THREAD.to_owned())
                .spawn_scoped(scope, move || {
                    // A statement an earlier call left running holds
                    // SQLite's memory, whose limit the verb would share:
                    // it runs once that has ended, and not at all if the
                    // call is stopped or its deadline comes first.
                    let outcome = (settle(runner, call, due) && call.begin())
                        .then(|| prepared.run(runner, &call.signals));
                    // Lateness is judged here, where the verb ends, not where
                    // the worker sees it end: it may be busy sending the
                    // call's progress to a client slow to read it.
                    if due.is_none_or(|due| Instant::now() < due) {
                        call.signals.returned();
                    }
                    // The worker's wait ends as `done` goes, here or as a
                    // panic unwinds.
                    drop(done);
                    outcome
                });
            let verb = match spawned {
                Ok(verb) => verb,
                Err(e) => {
                    let error = RpcError::internal(format!("cannot start the call's thread: {e}"));
                    return Some(Err(error));
                }
            };
            self.watch(call, params, prepared, deadline, due, started, &verb_done);
            let outcome = verb.join();
            if !call.is_open() {
                debug!("request {} ended: its answer was sent or not owed", call.id);
                return None;
            }
            // A call past its point of no return is answered with what its
            // verb did, however long it took, and so is one whose verb
            // returned before its deadline.
            let late = !call.signals.final_result() && due.is_some_and(|due| Instant::now() >= due);
            let result = if late {
                self.expired(prepared, deadline, !call.never_ran())
            } else {
                match outcome {
                    Ok(Some(outcome)) => prepared.result(outcome),
                    // Stopped or out of time while it waited: an open call
                    // was not stopped, so its deadline came.
                    Ok(None) => self.expired(prepared, deadline, !call.never_ran()),
                    Err(_) => Err(RpcError::internal(panicked(
                        &format!("{}'s verb panicked", prepared.tool().name()),
                        call.signals.committed(),
                    ))),
                }
            };
            Some(result)
        })
    }

    /// Waits for the call's verb to return, sending the call's progress
    /// meanwhile, and answers the call `deadline_exceeded` at `due` unless
    /// its verb is past its point of no return by then.
    #[allow(clippy::too_many_arguments)]
    fn watch(
        &self,
        call: &Call,
        params: Option<&Map<String, Value>>,
        prepared: &Prepared<'_>,
        deadline: Duration,
        mut due: Option<Instant>,
        started: Instant,
        verb_done: &mpsc::Receiver<()>,
    ) {
        let every = self.timing.progress_every.max(MIN_PROGRESS_EVERY);
        let mut reporter = progress::token(params)
            .map(|token| Reporter::new(token, Arc::clone(&call.signals.entries)));
        let mut tick = started + every;
        loop {
            let wake = match (&reporter, due) {
                (Some(_), Some(due)) => Some(tick.min(due)),
                (Some(_), None) => Some(tick),
                (None, due) => due,
            };
            let waited = match wake {
                Some(at) => verb_done.recv_timeout(at.saturating_duration_since(Instant::now())),
                None => verb_done.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            // Nothing is ever sent: the channel disconnects as the verb ends.
            if !matches!(waited, Err(RecvTimeoutError::Timeout)) {
                return;
            }
            let now = Instant::now();
            if due.is_some_and(|due| now >= due) {
                // Answered, nothing more goes out about the call; or past its
                // point of no return, still reporting until its verb returns.
                if self.expire(call, prepared, deadline) {
                    reporter = None;
                }
                due = None;
                continue;
            }
            if let Some(reporter) = &mut reporter
                && now >= tick
            {
                report(call, reporter);
                while tick <= now {
                    tick += every;
                }
            }
        }
    }

    /// The call ran past its deadline: tells its verb to stop, and answers
    /// it `deadline_exceeded`; whether it did. A call past its point of no
    /// return is neither stopped nor answered here: it is answered with its
    /// result once its verb returns. The answer is held while the call is
    /// stopped, so the verb, once stopped, cannot have the call answered.
    /// A verb still waiting to begin never will.
    fn expire(&self, call: &Call, prepared: &Prepared<'_>, deadline: Duration) -> bool {
        let mut owed = call.responder();
        let ran = !call.never_ran();
        if !call.signals.stop() {
            info!(
                "request {} reached its deadline of {} past its point of no return, or as its \
                 verb returned: it is answered with its result once its verb returns",
                call.id,
                spoken(deadline)
            );
            return false;
        }
        let responder = owed.take();
        drop(owed);
        if let Some(responder) = responder {
            info!(
                "request {} ran past its deadline of {}",
                call.id,
                spoken(deadline)
            );
            let result = self.expired(prepared, deadline, ran);
            send(responder, self.written(call.revision, result));
        }
        true
    }

    /// The result of a call past its deadline: `deadline_exceeded`, as its
    /// verb would write the error, for a verb that `ran` and for one that
    /// waited all the while for a statement an earlier call left running.
    fn expired(
        &self,
        prepared: &Prepared<'_>,
        deadline: Duration,
        ran: bool,
    ) -> Result<CallResult, RpcError> {
        let tool = prepared.tool().name();
        if !ran {
            let refusal = Refusal {
                code: "deadline_exceeded",
                message: format!(
                    "{tool} did not run by its deadline of {}: a statement an earlier \
                     duscope_query call left running had not ended",
                    spoken(deadline)
                ),
                hint: format!(
                    "Call {tool} again once that statement has ended, which can take minutes"
                ),
            };
            return prepared.result(self.tools.runner.refuse(&refusal));
        }
        let command = prepared
            .verb()
            .map_or_else(|| "duscope".to_owned(), |verb| format!("duscope {verb}"));
        // A statement reads the whole scan, and has a deadline in a terminal
        // too.
        let (narrower, there) = if prepared.verb() == Some("query") {
            let most = MAX_TIMEOUT.as_secs();
            let there = format!("--timeout gives a statement up to {most} s");
            ("with a narrower statement", there)
        } else {
            ("on a smaller directory", "no deadline applies".to_owned())
        };
        let refusal = Refusal {
            code: "deadline_exceeded",
            message: format!("{tool} ran past its deadline of {}", spoken(deadline)),
            hint: format!(
                "Call {tool} again {narrower}, or run {command} in a terminal, where {there}"
            ),
        };
        prepared.result(self.tools.runner.refuse(&refusal))
    }

    /// Answers `call` with `result`, unless it was answered or cancelled.
    fn answer(&self, call: &Call, result: Result<CallResult, RpcError>) {
        let responder = call.responder().take();
        let Some(responder) = responder else {
            return;
        };
        match &result {
            Ok(result) if result.is_error() => {
                debug!("tools/call {} answered with an error", call.id);
            }
            Ok(_) => debug!("tools/call {} answered", call.id),
            Err(error) => debug!("tools/call {} failed: {error}", call.id),
        }
        send(responder, self.written(call.revision, result));
    }

    /// `result` as `revision` writes it.
    fn written(
        &self,
        revision: Revision,
        result: Result<CallResult, RpcError>,
    ) -> Result<Box<RawValue>, RpcError> {
        result.and_then(|result| server::finish(&self.config, revision, &result))
    }
}

/// Waits for what earlier calls left running to end
/// ([`Runner::settled`]): whether it has, before `due` and before the call
/// was stopped (cancelled, past its deadline, or its client gone). The end
/// of the input does not stop a waiting call, as it does not stop a running
/// one. With nothing left running the verb begins at once, stopped or not,
/// and a stopped one stops by itself, as it always has.
fn settle(runner: &dyn Runner, call: &Call, due: Option<Instant>) -> bool {
    let stopped = || call.signals.cancel.load(Ordering::Relaxed);
    if runner.settled(Instant::now()) {
        return true;
    }
    call.waits();
    info!(
        "request {} waits for a statement an earlier duscope_query call left running",
        call.id
    );
    loop {
        if stopped() {
            return false;
        }
        let soon = Instant::now() + SETTLE_EVERY;
        let until = due.map_or(soon, |due| due.min(soon));
        if runner.settled(until) {
            // Stopped as it ended: having waited, the verb does not begin.
            return !stopped();
        }
        if due.is_some_and(|due| Instant::now() >= due) {
            return false;
        }
    }
}

/// Sends the call's progress, when its count has grown since the last and
/// it is still owed an answer. A progress that cannot be sent means its
/// answer could not be either: the call is cancelled, unless it is past its
/// point of no return.
fn report(call: &Call, reporter: &mut Reporter) {
    let owed = call.responder();
    let Some(responder) = owed.as_ref() else {
        return;
    };
    let Some(params) = reporter.next() else {
        return;
    };
    let Err(e) = responder.notify(PROGRESS, Some(&params)) else {
        return;
    };
    // The cancellation takes the responder.
    drop(owed);
    if call.cancel() {
        info!(
            "request {} is told to stop: its progress could not be sent ({e})",
            call.id
        );
    } else {
        info!(
            "request {}'s progress could not be sent ({e}); past its point of no return, it \
             runs to its end",
            call.id
        );
    }
}

/// Answers a request the queue cannot hold.
fn refuse_busy(responder: Responder) {
    info!("request {} refused: the queue is full", responder.id());
    send(responder, Err(server_busy()));
}

/// Sends a response. A failed write stops the transport, which reports it.
fn send(responder: Responder, outcome: Result<Box<RawValue>, RpcError>) {
    let id = responder.id().clone();
    if let Err(e) = responder.respond_raw(outcome) {
        debug!("could not answer request {id}: {e}");
    }
}

/// Why a call failed when its verb, or the server, panicked: `subject`, and,
/// for a call past its point of no return, that some of what it asked for
/// may be done, which nothing can now report.
fn panicked(subject: &str, committed: bool) -> String {
    if committed {
        format!(
            "{subject} past its point of no return: some of what the call asked for may be done"
        )
    } else {
        subject.to_owned()
    }
}

/// `duration` in words: "10 minutes", "30 seconds", or milliseconds below a
/// whole second.
fn spoken(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let plural = |n: u64| if n == 1 { "" } else { "s" };
    if seconds >= 60 && seconds % 60 == 0 && duration.subsec_nanos() == 0 {
        let minutes = seconds / 60;
        format!("{minutes} minute{}", plural(minutes))
    } else if seconds > 0 && duration.subsec_nanos() == 0 {
        format!("{seconds} second{}", plural(seconds))
    } else {
        format!("{} ms", duration.as_millis())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
