//! What holds a statement to its `--timeout`.
//!
//! `SQLite` looks at its progress handler between a statement's steps, and
//! only where the program jumps back: a function's call is one step, and a
//! row's columns are computed without a jump. It looks at an interrupt
//! there too, and also within a step and as it reads a statement's text:
//! the step that counts a whole table (`count(*)`) walks every page of it
//! looking at nothing but an interrupt, and on a file whose pages lead back
//! to one another that walk never ends. So the statement runs on a thread of its
//! own ([`Statements::run`]), whose caller is answered at the deadline
//! whatever the thread is doing; from the deadline on its connection is
//! interrupted, for as long as its statement runs ([`running`]); and most
//! of the functions that could take longest look at the clock themselves
//! ([`Clock`]), so that what the caller stopped waiting for ends soon. What
//! the interrupt cannot stop either, a function's call under way and the
//! rest of a row's columns, runs to its end, holding the memory it took,
//! and the next statement waits for it ([`Statements::ended`]).

use std::cell::RefCell;
use std::convert::Infallible;
use std::fmt;
use std::io;
use std::panic::resume_unwind;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::{Connection, Error, InterruptHandle, ffi};

/// How long past its deadline a statement may take to stop, interrupted or
/// by itself: the most its answer comes late.
const GRACE: Duration = Duration::from_millis(250);

/// The stack a statement runs on, a main thread's: `SQLite` recurses into
/// what a statement nests.
const STACK: usize = 8 << 20;

/// How often a statement past its deadline is interrupted again until it
/// ends: `SQLite` forgets an interrupt that comes between two statements of
/// a connection as the second starts.
const AGAIN: Duration = Duration::from_millis(10);

/// The name of the thread a statement runs on, which a panic on it shows.
pub const STATEMENT_THREAD: &str = "duscope-sql-statement";

/// The statements that ran past their deadlines and have not ended yet.
/// The next one waits for them: one that its caller stopped waiting for
/// still holds its memory and a core.
#[derive(Debug, Default)]
pub struct Statements(Mutex<Vec<Left>>);

/// A statement on a thread of its own: the thread's end, which nothing is
/// sent on, and what interrupts its connection.
#[derive(Debug)]
struct Left {
    end: Receiver<Infallible>,
    interrupt: Arc<Interrupt>,
}

/// Why a statement has no answer by its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unanswered {
    /// It ran past its deadline, and may run on.
    Ran,
    /// It never started: the statements left running had not ended by
    /// then.
    Behind,
}

impl Statements {
    /// None is running.
    pub const fn new() -> Self {
        Statements(Mutex::new(Vec::new()))
    }

    /// What `run` returns, run on a thread of its own, or why there is none
    /// by `deadline`: it ran past it, or never started. The error is the
    /// thread's, if it cannot start. From `deadline` on, the connection the
    /// thread gives [`running`] is interrupted until its statement ends,
    /// which the answer waits for a moment ([`GRACE`]); a statement still
    /// running at `deadline` ran past it, whatever it answers after.
    pub fn run<T: Send + 'static>(
        &self,
        deadline: Instant,
        run: impl FnOnce() -> T + Send + 'static,
    ) -> io::Result<Result<T, Unanswered>> {
        if !self.ended(deadline) {
            return Ok(Err(Unanswered::Behind));
        }
        // Nothing is sent: the thread's end, a panic's too, disconnects it.
        let (running, end) = mpsc::channel::<Infallible>();
        let interrupt = Arc::new(Interrupt::default());
        let its = Arc::clone(&interrupt);
        // A name of its own, not its caller's: once its caller is answered
        // it can run on, beside whatever the process does next.
        let thread = thread::Builder::new()
            .name(STATEMENT_THREAD.to_owned())
            .stack_size(STACK)
            .spawn(move || {
                let _running = running;
                INTERRUPT.with(|own| *own.borrow_mut() = Some(its));
                run()
            })?;
        let left = Left { end, interrupt };
        if !over(&left.end, deadline) && !left.ends(deadline + GRACE) {
            self.left().push(left);
            return Ok(Err(Unanswered::Ran));
        }
        match thread.join() {
            Ok(_) if left.interrupt.fired() => Ok(Err(Unanswered::Ran)),
            Ok(answer) => Ok(Ok(answer)),
            Err(panic) => resume_unwind(panic),
        }
    }

    /// Waits for the statements left running, interrupting each until it
    /// ends: whether they ended by `deadline`. While it waits it holds them
    /// out of the list, so another caller in the same process would see
    /// none left; the binary never has two callers.
    pub fn ended(&self, deadline: Instant) -> bool {
        let mut left = std::mem::take(&mut *self.left());
        left.retain(|statement| !statement.ends(deadline));
        let ended = left.is_empty();
        self.left().append(&mut left);
        ended
    }

    fn left(&self) -> MutexGuard<'_, Vec<Left>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Left {
    /// Whether the statement's thread ends by `deadline`, its connection
    /// interrupted until then.
    fn ends(&self, deadline: Instant) -> bool {
        loop {
            self.interrupt.now();
            if over(&self.end, deadline.min(Instant::now() + AGAIN)) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
        }
    }
}

/// What interrupts a statement's connection: the handle its thread leaves
/// for as long as the statement runs ([`running`]).
#[derive(Default)]
struct Interrupt(Mutex<Handle>);

#[derive(Default)]
struct Handle {
    /// The connection's, while its statement runs.
    running: Option<InterruptHandle>,
    /// Whether the connection was interrupted while it ran.
    fired: bool,
}

impl Interrupt {
    /// Interrupts the connection if its statement runs.
    fn now(&self) {
        self.fire(InterruptHandle::interrupt);
    }

    /// Calls `interrupt` on the connection's handle if its statement runs,
    /// holding the lock the statement's thread takes as the statement ends:
    /// so the end waits for an interrupt under way, and none reaches a
    /// statement that comes after it on the connection, which `SQLite`
    /// would stop if it started while the interrupt was still to land.
    fn fire(&self, interrupt: impl FnOnce(&InterruptHandle)) {
        let mut handle = self.handle();
        if let Some(running) = &handle.running {
            interrupt(running);
            handle.fired = true;
        }
    }

    /// Whether [`Interrupt::now`] interrupted the connection.
    fn fired(&self) -> bool {
        self.handle().fired
    }

    fn handle(&self) -> MutexGuard<'_, Handle> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl fmt::Debug for Interrupt {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let handle = self.handle();
        f.debug_struct("Interrupt")
            .field("running", &handle.running.is_some())
            .field("fired", &handle.fired)
            .finish()
    }
}

thread_local! {
    /// On the thread [`Statements::run`] starts, what interrupts the
    /// statement's connection.
    static INTERRUPT: RefCell<Option<Arc<Interrupt>>> = const { RefCell::new(None) };
}

/// From now until it is dropped, the statement this thread runs on `db` is
/// interrupted once its deadline has passed. On a thread that
/// [`Statements::run`] did not start, nothing interrupts it.
#[must_use = "dropped, the statement has ended"]
pub fn running(db: &Connection) -> Running {
    let interrupt = INTERRUPT.with(|own| own.borrow().clone());
    if let Some(interrupt) = &interrupt {
        interrupt.handle().running = Some(db.get_interrupt_handle());
    }
    Running(interrupt)
}

/// A statement running on the connection [`running`] was given; dropped,
/// it has ended, and nothing interrupts the connection again.
#[derive(Debug)]
pub struct Running(Option<Arc<Interrupt>>);

impl Drop for Running {
    fn drop(&mut self) {
        if let Some(interrupt) = &self.0 {
            interrupt.handle().running = None;
        }
    }
}

/// Whether the thread that `end` is connected to ends by `deadline`.
fn over(end: &Receiver<Infallible>, deadline: Instant) -> bool {
    let left = deadline.saturating_duration_since(Instant::now());
    end.recv_timeout(left) == Err(RecvTimeoutError::Disconnected)
}

/// The steps a function takes between looks at the clock.
const STEPS: usize = 1 << 16;

/// A function's look at the clock: cheap enough for its innermost loop.
#[derive(Debug)]
pub struct Clock {
    deadline: Instant,
    steps: usize,
}

/// The deadline has passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Late;

impl Clock {
    /// For one call under `deadline`.
    pub fn new(deadline: Instant) -> Self {
        Clock { deadline, steps: 0 }
    }

    /// Counts `steps`, a byte compared or copied each, and looks at the
    /// clock once there are enough.
    pub fn spend(&mut self, steps: usize) -> Result<(), Late> {
        self.steps = self.steps.saturating_add(steps);
        if self.steps < STEPS {
            return Ok(());
        }
        self.steps = 0;
        self.look()
    }

    /// Looks at the clock now.
    pub fn look(&self) -> Result<(), Late> {
        if Instant::now() < self.deadline {
            Ok(())
        } else {
            Err(Late)
        }
    }
}

/// As the progress handler stops a statement.
impl From<Late> for Error {
    fn from(_: Late) -> Self {
        Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_INTERRUPT), None)
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::functions::FunctionFlags;

    use super::*;

    const SOON: Duration = Duration::from_millis(50);
    const LATER: Duration = Duration::from_secs(60);

    fn run<T: Send + 'static>(
        statements: &Statements,
        timeout: Duration,
        run: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, Unanswered> {
        statements.run(Instant::now() + timeout, run).unwrap()
    }

    #[test]
    fn p5_core_14_a_statement_past_its_deadline_is_not_waited_for_but_by_the_next() {
        let statements = Statements::default();
        assert_eq!(run(&statements, LATER, || 1), Ok(1));
        let (end, ends) = mpsc::channel::<()>();
        let started = Instant::now();
        // It looks at no clock, and ends when `end` goes.
        let ran = run(&statements, SOON, move || ends.recv().is_ok());
        assert_eq!(ran, Err(Unanswered::Ran));
        assert!(started.elapsed() < LATER / 2);
        // While it runs, no other starts, and the next is told so.
        let behind = run(&statements, SOON, || panic!("started"));
        assert_eq!(behind, Err::<(), _>(Unanswered::Behind));
        assert!(!statements.ended(Instant::now() + SOON));
        drop(end);
        assert!(statements.ended(Instant::now() + LATER));
        assert_eq!(run(&statements, LATER, || 2), Ok(2));
    }

    #[test]
    fn p5_core_14_a_statement_runs_on_a_thread_of_its_own_name_and_its_panic_is_its_callers() {
        let caller = thread::Builder::new().name("the caller".to_owned());
        let panicked = caller.spawn(|| {
            let name = || thread::current().name().map(str::to_owned);
            let name = run(&Statements::default(), LATER, name).unwrap();
            run(&Statements::default(), LATER, || -> () {
                panic!("{}", name.unwrap())
            })
        });
        let panic = panicked.unwrap().join().unwrap_err();
        assert_eq!(panic.downcast_ref::<String>().unwrap(), STATEMENT_THREAD);
    }

    /// A statement that only an interrupt ends: no progress handler, no
    /// clock.
    const ENDLESS: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) \
                           SELECT count(*) FROM c";

    /// A statement of some milliseconds, many more than an interrupt's
    /// period ([`AGAIN`]).
    const MILLION: &str = "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c \
                           WHERE x < 1000000) SELECT count(*) FROM c";

    fn interrupted(answer: &rusqlite::Result<i64>) -> bool {
        matches!(answer, Err(Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::OperationInterrupted)
    }

    /// Past its deadline the statement is interrupted, and answered once it
    /// has ended; the next statement on its connection, run while the
    /// thread's end is still awaited, is not.
    #[test]
    fn p5_sec_23_an_interrupt_ends_its_statement_and_not_the_next() {
        let statements = Statements::default();
        let (sent, got) = mpsc::channel();
        let ran = run(&statements, SOON, move || {
            let db = Connection::open_in_memory().unwrap();
            let running = running(&db);
            let endless = db.query_row(ENDLESS, [], |row| row.get::<_, i64>(0));
            drop(running);
            let next = db.query_row(MILLION, [], |row| row.get::<_, i64>(0));
            sent.send((endless, next)).unwrap();
        });
        assert_eq!(ran, Err(Unanswered::Ran));
        let (endless, next) = got.recv_timeout(LATER).unwrap();
        assert!(interrupted(&endless), "{endless:?}");
        assert_eq!(next, Ok(1_000_000));
        assert!(statements.ended(Instant::now() + LATER));
    }

    /// [`ENDLESS`], whose first row calls `started()`.
    const ENDLESS_COUNTED: &str = "WITH RECURSIVE c(x) AS (SELECT started() UNION ALL \
                                   SELECT x + 1 FROM c) SELECT count(*) FROM c";

    /// An interrupt that comes between two statements, which `SQLite`
    /// forgets as the second starts, comes again. The second starts once
    /// the first interrupt has landed between them, and says when it
    /// started. One that could start only after the last interrupt
    /// [`Statements::run`] sends, at the deadline and [`GRACE`], on a
    /// runner that kept its thread off the processor that long, is ended
    /// by the wait for it, and the test fails at once, saying so, where
    /// the statement would have run on until the test gave up.
    #[test]
    fn p5_sec_23_an_interrupt_between_statements_comes_again() {
        let statements = Statements::default();
        let deadline = Instant::now() + SOON;
        let (sent, got) = mpsc::channel();
        let (started, starts) = mpsc::channel();
        let ran = statements
            .run(deadline, move || {
                let db = Connection::open_in_memory().unwrap();
                let flags = FunctionFlags::SQLITE_UTF8;
                db.create_scalar_function("started", 0, flags, move |_| {
                    started.send(Instant::now()).ok();
                    Ok(1)
                })
                .unwrap();
                let interrupt = INTERRUPT.with(|own| own.borrow().clone()).unwrap();
                let _running = running(&db);
                while !interrupt.fired() && Instant::now() < deadline + GRACE {
                    thread::sleep(Duration::from_millis(1));
                }
                sent.send(db.query_row(ENDLESS_COUNTED, [], |row| row.get::<_, i64>(0)))
                    .unwrap();
            })
            .unwrap();
        assert_eq!(ran, Err(Unanswered::Ran));
        if !statements.left().is_empty() {
            // It ran past every interrupt `run` sends: end it before
            // failing.
            let ended = statements.ended(Instant::now() + LATER);
            let late = starts
                .recv_timeout(SOON)
                .map(|at| at.saturating_duration_since(deadline));
            let ended = if ended { "" } else { ", and has not ended" };
            match late {
                Ok(late) if late > GRACE => panic!(
                    "starved: the statement started {late:?} past its deadline, after the last \
                     interrupt `run` sends at {GRACE:?}: its thread was kept off the processor \
                     that long{ended}"
                ),
                Ok(late) => panic!(
                    "the interrupt did not come again: the statement started {late:?} past its \
                     deadline and ran past the last interrupt `run` sends at {GRACE:?}{ended}"
                ),
                Err(none) => panic!(
                    "the statement ran past the last interrupt `run` sends at {GRACE:?} before \
                     its first row ({none}){ended}"
                ),
            }
        }
        let endless = got.recv_timeout(LATER).unwrap();
        assert!(interrupted(&endless), "{endless:?}");
    }

    /// A statement that starts only after its caller stopped waiting for
    /// it, past every interrupt of [`Statements::run`], is interrupted by
    /// the next statement's wait for it ([`Statements::ended`]), and ends.
    #[test]
    fn p5_sec_23_the_wait_for_a_statement_left_running_interrupts_it() {
        let statements = Statements::default();
        let (sent, got) = mpsc::channel();
        let ran = run(&statements, SOON, move || {
            let db = Connection::open_in_memory().unwrap();
            let _running = running(&db);
            thread::sleep(GRACE + SOON * 4);
            sent.send(db.query_row(ENDLESS, [], |row| row.get::<_, i64>(0)))
                .unwrap();
        });
        assert_eq!(ran, Err(Unanswered::Ran));
        assert!(statements.ended(Instant::now() + LATER));
        let endless = got.recv_timeout(LATER).unwrap();
        assert!(interrupted(&endless), "{endless:?}");
    }

    /// [`MILLION`], whose first row calls `started()`.
    const COUNTED: &str = "WITH RECURSIVE c(x) AS (SELECT started() UNION ALL SELECT x + 1 \
                           FROM c WHERE x < 1000000) SELECT count(*) FROM c";

    /// A statement that ends by itself while an interrupt of it is under
    /// way has ended only once the interrupt has landed, so the next
    /// statement on the connection, started at once, runs to its end. The
    /// interrupt here lands as soon as that next statement has started, and
    /// so in it, if the first one's end did not wait for it.
    #[test]
    fn p5_sec_23_an_interrupt_under_way_lands_before_its_statement_has_ended() {
        let interrupt = Arc::new(Interrupt::default());
        let its = Arc::clone(&interrupt);
        let (armed, is_armed) = mpsc::channel();
        let (under_way, is_under_way) = mpsc::channel();
        let (started, has_started) = mpsc::channel();
        let statement = thread::spawn(move || {
            INTERRUPT.with(|own| *own.borrow_mut() = Some(its));
            let db = Connection::open_in_memory().unwrap();
            let flags = FunctionFlags::SQLITE_UTF8;
            db.create_scalar_function("started", 0, flags, move |_| {
                started.send(()).ok();
                Ok(1)
            })
            .unwrap();
            let running = running(&db);
            armed.send(()).unwrap();
            let one = db.query_row("SELECT 1", [], |row| row.get::<_, i64>(0));
            is_under_way.recv().unwrap();
            drop(running);
            let next = db.query_row(COUNTED, [], |row| row.get::<_, i64>(0));
            (one, next)
        });
        is_armed.recv().unwrap();
        interrupt.fire(|handle| {
            under_way.send(()).unwrap();
            // The next statement cannot start while this holds the lock.
            let _ = has_started.recv_timeout(SOON);
            handle.interrupt();
        });
        let (one, next) = statement.join().unwrap();
        assert_eq!(one, Ok(1));
        assert_eq!(next, Ok(1_000_000));
    }

    /// Off a statement's thread, nothing interrupts the connection.
    #[test]
    fn p5_sec_23_off_a_statements_thread_nothing_interrupts() {
        let db = Connection::open_in_memory().unwrap();
        let running = running(&db);
        assert!(running.0.is_none());
        assert_eq!(
            db.query_row(MILLION, [], |row| row.get::<_, i64>(0)),
            Ok(1_000_000)
        );
    }
}
