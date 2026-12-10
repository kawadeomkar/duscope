//! What holds a statement to its `--timeout`.
//!
//! `SQLite` looks at its progress handler, and at an interrupt, between a
//! statement's steps, and only where the program jumps back: a function's
//! call is one step, and a row's columns are computed without a jump. So
//! the statement runs on a thread of its own ([`Statements::run`]), whose
//! caller is answered at the deadline whatever the thread is doing, and
//! most of the functions that could take longest look at the clock
//! themselves ([`Clock`]), so that what the caller stopped waiting for ends
//! soon. What does not runs to its end, holding the memory it took, and
//! the next statement waits for it ([`Statements::ended`]).

use std::convert::Infallible;
use std::io;
use std::panic::resume_unwind;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::{Error, ffi};

/// How long past its deadline a statement may take to stop by itself: the
/// most its answer comes late.
const GRACE: Duration = Duration::from_millis(250);

/// The stack a statement runs on, a main thread's: `SQLite` recurses into
/// what a statement nests.
const STACK: usize = 8 << 20;

/// The name of the thread a statement runs on, which a panic on it shows.
pub const STATEMENT_THREAD: &str = "duscope-sql-statement";

/// The statements that ran past their deadlines and have not ended yet.
/// The next one waits for them: one that its caller stopped waiting for
/// still holds its memory and a core.
#[derive(Debug, Default)]
pub struct Statements(Mutex<Vec<Receiver<Infallible>>>);

/// Why a statement has no answer by its deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unanswered {
    /// It ran past its deadline, and runs on.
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
    /// thread's, if it cannot start.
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
        // A name of its own, not its caller's: once its caller is answered
        // it can run on, beside whatever the process does next.
        let thread = thread::Builder::new()
            .name(STATEMENT_THREAD.to_owned())
            .stack_size(STACK)
            .spawn(move || {
                let _running = running;
                run()
            })?;
        if !over(&end, deadline + GRACE) {
            self.left().push(end);
            return Ok(Err(Unanswered::Ran));
        }
        match thread.join() {
            Ok(answer) => Ok(Ok(answer)),
            Err(panic) => resume_unwind(panic),
        }
    }

    /// Waits for the statements left running: whether they ended by
    /// `deadline`. While it waits it holds them out of the list, so another
    /// caller in the same process would see none left; the binary never has
    /// two callers.
    pub fn ended(&self, deadline: Instant) -> bool {
        let mut left = std::mem::take(&mut *self.left());
        left.retain(|end| !over(end, deadline));
        let ended = left.is_empty();
        self.left().append(&mut left);
        ended
    }

    fn left(&self) -> std::sync::MutexGuard<'_, Vec<Receiver<Infallible>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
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
}
