//! SIGINT: a handler that records Ctrl-C and wakes a thread through a pipe;
//! the process's one watcher, which takes each Ctrl-C to the walks armed
//! when it came ([`watch`]); the calls a program with a waiting thread of
//! its own makes instead ([`cancel_on_interrupt`], [`wait_for_interrupt`],
//! [`stand_down`]); and the action the handler replaced, which a program
//! that cannot wait for it puts back.

use std::io;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

/// The flag SIGINT sets; null until a handler is installed. It points to
/// [`CTRL_C`] once a walk is armed through [`watch`]; after
/// [`cancel_on_interrupt`], it holds a reference from `Arc::into_raw` that
/// is never given back. Either way the flag outlives every signal.
static FLAG: AtomicPtr<AtomicBool> = AtomicPtr::new(ptr::null_mut());

/// The flag SIGINT sets once a walk is armed through [`watch`]: a Ctrl-C
/// not yet taken to the walks it reached ([`Watches::route`]).
static CTRL_C: AtomicBool = AtomicBool::new(false);

/// The pipe the handler wakes a waiting thread through: it writes to
/// `WAKE`, the waiter reads `WAIT`. -1 until the first handler is
/// installed; open for the rest of the process.
static WAKE: AtomicI32 = AtomicI32::new(-1);
static WAIT: AtomicI32 = AtomicI32::new(-1);

/// SIGINT's action before the handler was installed, which [`restore`]
/// puts back; `None` while the handler is not installed. The handler never
/// reads it. Its lock is held through each installation, so that two
/// threads installing at once never open two pipes.
static BEFORE: Mutex<Option<libc::sigaction>> = Mutex::new(None);

/// The walks armed through [`watch`], and whether the watcher runs.
static WATCHES: Mutex<Watches> = Mutex::new(Watches::new());

/// What a byte on the pipe means.
const INTERRUPTED: u8 = b'i';
const STOOD_DOWN: u8 = b's';

extern "C" fn on_interrupt(_signal: libc::c_int) {
    let flag = FLAG.load(Ordering::Acquire);
    if !flag.is_null() {
        // SAFETY: a non-null FLAG points to CTRL_C, a static, or came from
        // `Arc::into_raw` and is never released, so it points to a live
        // `AtomicBool`; an atomic store is async-signal-safe.
        unsafe { (*flag).store(true, Ordering::SeqCst) };
    }
    let saved = io::Error::last_os_error().raw_os_error().unwrap_or(0);
    wake(INTERRUPTED);
    // The interrupted code may be about to read errno.
    super::set_errno(saved);
}

/// Writes `byte` to the wake-up pipe, if there is one. A full pipe only
/// loses a wake-up that is already pending.
fn wake(byte: u8) {
    let fd = WAKE.load(Ordering::Acquire);
    if fd >= 0 {
        // SAFETY: write(2) is async-signal-safe; `fd` is the pipe's write
        // end, open for the rest of the process, and `byte` lives through
        // the call.
        unsafe { libc::write(fd, (&raw const byte).cast(), 1) };
    }
}

/// Opens the wake-up pipe once: both ends close on exec and never block.
/// The handler cannot hang on a full pipe, and a reader that finds the
/// byte it was woken for taken by another reader waits again ([`take`])
/// rather than in `read`. Called under [`BEFORE`]'s lock.
fn open_pipe() -> io::Result<()> {
    if WAIT.load(Ordering::Acquire) >= 0 {
        return Ok(());
    }
    let mut fds = [-1; 2];
    // SAFETY: `fds` is writable for the two descriptors pipe(2) returns.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in fds {
        // SAFETY: `fd` was just returned by pipe(2) and is ours.
        let ok = unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == 0
                && libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) == 0
        };
        if !ok {
            let error = io::Error::last_os_error();
            // SAFETY: both descriptors are ours and closed once.
            unsafe {
                libc::close(fds[0]);
                libc::close(fds[1]);
            }
            return Err(error);
        }
    }
    WAKE.store(fds[1], Ordering::Release);
    WAIT.store(fds[0], Ordering::Release);
    Ok(())
}

/// Takes a byte from the pipe's read end, `fd`, waiting until there is
/// one: `poll` waits, and a byte another reader takes between the two
/// leaves this one waiting in `poll` again, never in `read`. An error only
/// where the pipe itself fails, which it does not while the process runs.
fn take(fd: libc::c_int) -> io::Result<u8> {
    let mut byte = 0u8;
    loop {
        let mut ready = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `ready` is one valid pollfd that lives through the call;
        // a negative timeout waits until the pipe is readable.
        if unsafe { libc::poll(&raw mut ready, 1, -1) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
        // SAFETY: `fd` is the pipe's read end, open for the rest of the
        // process and never blocking, and `byte` is writable for one byte.
        match unsafe { libc::read(fd, (&raw mut byte).cast(), 1) } {
            1 => return Ok(byte),
            0 => return Err(io::ErrorKind::UnexpectedEof.into()),
            _ => {
                let error = io::Error::last_os_error();
                if !matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) {
                    return Err(error);
                }
            }
        }
    }
}

/// Blocks until SIGINT arrives (`true`) or [`stand_down`] is called
/// (`false`); `false` at once when no handler was installed.
pub(crate) fn wait_for_interrupt() -> bool {
    let fd = WAIT.load(Ordering::Acquire);
    fd >= 0 && take(fd).is_ok_and(|byte| byte == INTERRUPTED)
}

/// Wakes a thread waiting in [`wait_for_interrupt`], which returns
/// `false`. The handler stays: a later SIGINT still sets the flag.
pub(crate) fn stand_down() {
    wake(STOOD_DOWN);
}

/// Empties the pipe of wake-ups no thread waited for (a SIGINT after the
/// last stand-down), so the next waiter is not woken by an old one. The
/// read end never blocks: the drain ends once the pipe is empty, whoever
/// took its last byte.
fn drain() {
    let fd = WAIT.load(Ordering::Acquire);
    if fd < 0 {
        return;
    }
    let mut byte = 0u8;
    // SAFETY: `fd` is the pipe's read end, open for the rest of the process
    // and never blocking, and `byte` is writable for one byte.
    while unsafe { libc::read(fd, (&raw mut byte).cast(), 1) } == 1 {}
}

/// Installs the handler, which then sets the flag `point` gives, called
/// once the pipe is open; `false`, installing nothing and calling nothing,
/// when SIGINT is ignored (as the shell leaves it for a background job).
/// The action the first installation replaces is kept for [`restore`]; a
/// later one, which replaces the handler with itself, keeps it.
fn install(point: impl FnOnce() -> *mut AtomicBool) -> io::Result<bool> {
    let mut before = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
    // SAFETY: `sigaction` is plain data, for which all-zero bytes are a
    // valid value.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new action only reads the current one into `current`,
    // which lives through the call.
    if unsafe { libc::sigaction(libc::SIGINT, ptr::null(), &raw mut current) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if current.sa_sigaction == libc::SIG_IGN {
        return Ok(false);
    }
    open_pipe()?;
    FLAG.store(point(), Ordering::Release);
    // SAFETY: `sigaction` is plain data, for which all-zero bytes are a
    // valid value; the fields that matter are set below.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
    action.sa_flags = libc::SA_RESTART;
    // SAFETY: `sa_mask` is a valid `sigset_t` for `sigemptyset` to clear,
    // and `action` lives through the `sigaction` call, which copies it.
    let installed = unsafe {
        libc::sigemptyset(&raw mut action.sa_mask);
        libc::sigaction(libc::SIGINT, &raw const action, ptr::null_mut())
    };
    if installed != 0 {
        return Err(io::Error::last_os_error());
    }
    before.get_or_insert(current);
    Ok(true)
}

/// Installs the handler, which sets `flag` on SIGINT, for a program with a
/// thread of its own waiting in [`wait_for_interrupt`]: the pipe is first
/// emptied of wake-ups no thread waited for. `false`, installing nothing,
/// when SIGINT is ignored. A flag set by an earlier call stays allocated,
/// since the handler may be reading it. A process that arms walks through
/// [`watch`] does not call it: the handler would no longer tell the
/// watcher of a Ctrl-C.
pub(crate) fn cancel_on_interrupt(flag: &Arc<AtomicBool>) -> io::Result<bool> {
    install(|| {
        drain();
        Arc::into_raw(Arc::clone(flag)).cast_mut()
    })
}

/// A walk armed through [`watch`].
struct Armed {
    id: u64,
    flag: Arc<AtomicBool>,
    action: fn(),
}

/// Who a Ctrl-C reaches: the walks armed when it came, or, with none armed,
/// the walk that stood down last.
struct Watches {
    /// Whether the watcher runs, SIGINT's handler setting [`CTRL_C`].
    running: bool,
    /// The id the next walk armed gets.
    next: u64,
    /// The walks armed now, in the order they were armed.
    armed: Vec<Armed>,
    /// The flag of the walk that stood down last, which a Ctrl-C while no
    /// walk is armed sets: the save that follows a walk reads it.
    last: Option<Arc<AtomicBool>>,
}

impl Watches {
    const fn new() -> Watches {
        Watches {
            running: false,
            next: 0,
            armed: Vec::new(),
            last: None,
        }
    }

    /// Takes the Ctrl-C `ctrl_c` holds, if any, to the walks it reached:
    /// each armed walk's flag is set, then each one's action is called, in
    /// the order they were armed; with none armed, the flag of the walk
    /// that stood down last is set, and nothing is called. The watcher
    /// calls it for each byte it takes, and each arm and stand-down before
    /// it changes who is armed, so that a Ctrl-C reaches the walks armed
    /// when it came, however late the watcher wakes: none armed after it,
    /// none stood down before it. One that comes before any walk was armed
    /// or stood down, which only the first walk's own arming can precede,
    /// between the handler's installation and the walk's arm, is left for
    /// the watcher, which takes it to that walk.
    fn route(&self, ctrl_c: &AtomicBool) {
        if self.armed.is_empty() && self.last.is_none() {
            return;
        }
        if !ctrl_c.swap(false, Ordering::SeqCst) {
            return;
        }
        if self.armed.is_empty() {
            if let Some(last) = &self.last {
                last.store(true, Ordering::SeqCst);
            }
            return;
        }
        for armed in &self.armed {
            armed.flag.store(true, Ordering::SeqCst);
        }
        for armed in &self.armed {
            (armed.action)();
        }
    }

    /// Arms a walk, whose id it returns: a Ctrl-C from now on sets `flag`
    /// and calls `action`.
    fn arm(&mut self, ctrl_c: &AtomicBool, flag: &Arc<AtomicBool>, action: fn()) -> u64 {
        self.route(ctrl_c);
        let id = self.next;
        self.next += 1;
        self.armed.push(Armed {
            id,
            flag: Arc::clone(flag),
            action,
        });
        id
    }

    /// Stands the walk `id` down: a Ctrl-C from now on calls nothing of it,
    /// and sets its flag only while it is the last stood down and no walk
    /// is armed.
    fn stand_down(&mut self, ctrl_c: &AtomicBool, id: u64) {
        self.route(ctrl_c);
        if let Some(at) = self.armed.iter().position(|armed| armed.id == id) {
            self.last = Some(self.armed.remove(at).flag);
        }
    }
}

/// The walks armed and the watcher, locked: every arm, stand-down and
/// Ctrl-C taken to a walk holds the lock, and a walk's action is called
/// under it.
fn watches() -> MutexGuard<'static, Watches> {
    WATCHES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A walk armed for Ctrl-C ([`watch_interrupt`](crate::watch_interrupt));
/// dropping it stands the walk down.
#[derive(Debug)]
#[must_use = "dropping it stands the walk down"]
pub struct InterruptWatch {
    id: u64,
}

impl Drop for InterruptWatch {
    fn drop(&mut self) {
        watches().stand_down(&CTRL_C, self.id);
    }
}

/// Arms Ctrl-C for a walk: until the guard is dropped, SIGINT sets `flag`
/// and calls `action`. The first walk armed installs the handler and
/// starts the process's one watcher thread, `interrupt`, which takes each
/// Ctrl-C to the walks armed when it came; arming and standing down later
/// touch neither the handler nor the pipe. `None`, arming nothing, when
/// SIGINT is ignored, or when the watcher cannot start, and SIGINT then
/// gets back the action the handler replaced.
pub(crate) fn watch(flag: &Arc<AtomicBool>, action: fn()) -> io::Result<Option<InterruptWatch>> {
    let mut watches = watches();
    if !watches.running {
        // A Ctrl-C the handler recorded for a watcher that did not start,
        // or has ended, is not this walk's.
        CTRL_C.store(false, Ordering::SeqCst);
        if !install(|| ptr::from_ref(&CTRL_C).cast_mut())? {
            return Ok(None);
        }
        let fd = WAIT.load(Ordering::Acquire);
        let started = thread::Builder::new()
            .name("interrupt".to_owned())
            .spawn(move || watcher(fd));
        if started.is_err() {
            // No thread would take a Ctrl-C to the walk, and a read of a
            // pipe or a terminal, which the kernel restarts after the
            // handler, might never end: SIGINT gets its earlier action
            // back, one sigaction(2) returned and so does not refuse.
            let _ = restore();
            return Ok(None);
        }
        watches.running = true;
    }
    let id = watches.arm(&CTRL_C, flag, action);
    Ok(Some(InterruptWatch { id }))
}

/// The process's one watcher, reading the pipe's read end `fd`: takes each
/// Ctrl-C to the walks it reached, for as long as the process runs. Should
/// the pipe fail, which it does not, SIGINT gets back the action the
/// handler replaced, and the next walk armed starts another watcher.
fn watcher(fd: libc::c_int) {
    while take(fd).is_ok() {
        watches().route(&CTRL_C);
    }
    let mut state = watches();
    state.running = false;
    let _ = restore();
}

/// Gives SIGINT back the action the handler replaced, for a program that
/// installed it and cannot start the thread that waits for it: Ctrl-C then
/// has its usual effect again, and the flag is no longer set. Nothing
/// happens when the handler is not installed.
pub(crate) fn restore() -> io::Result<()> {
    let mut before = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(action) = *before else {
        return Ok(());
    };
    // SAFETY: `action` is the action sigaction(2) returned for SIGINT, a
    // valid one to install again, and lives through the call, which copies
    // it.
    if unsafe { libc::sigaction(libc::SIGINT, &raw const action, ptr::null_mut()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    *before = None;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::{Watches, cancel_on_interrupt, on_interrupt, restore};

    /// SIGINT's handler now: `SIG_DFL`, `SIG_IGN` or a function. Not its
    /// flags, to which Linux's C library adds `SA_RESTORER` on every
    /// installation.
    fn handler() -> libc::sighandler_t {
        // SAFETY: `sigaction` is plain data, for which all-zero bytes are a
        // valid value.
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null new action only reads the current one into
        // `current`, which lives through the call.
        let read = unsafe { libc::sigaction(libc::SIGINT, ptr::null(), &raw mut current) };
        assert_eq!(read, 0);
        current.sa_sigaction
    }

    /// The action the handler replaced comes back, across a second
    /// installation, which replaces the handler with itself; a second
    /// restore changes nothing. Where the test runs with SIGINT ignored,
    /// nothing is installed and nothing changes.
    #[test]
    fn p5_core_09_restore_gives_sigint_back_the_action_the_handler_replaced() {
        let before = handler();
        let flag = Arc::new(AtomicBool::new(false));
        if cancel_on_interrupt(&flag).unwrap() {
            let installed = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
            assert_eq!(handler(), installed);
            assert!(cancel_on_interrupt(&flag).unwrap());
            assert_eq!(handler(), installed);
        } else {
            assert_eq!(before, libc::SIG_IGN);
        }
        restore().unwrap();
        assert_eq!(handler(), before);
        restore().unwrap();
        assert_eq!(handler(), before);
    }

    // The watches' own tests drive a `Watches` of their own and a flag of
    // their own standing for the handler's, set where a Ctrl-C comes: no
    // handler is installed, no thread started, and a Ctrl-C taken where the
    // test takes it, whenever the watcher would wake.

    fn flag() -> Arc<AtomicBool> {
        Arc::new(AtomicBool::new(false))
    }

    fn set(flag: &AtomicBool) -> bool {
        flag.load(Ordering::SeqCst)
    }

    #[test]
    fn p5_walk_15_a_ctrl_c_reaches_the_walk_armed_now_and_not_one_stood_down() {
        static FIRST: AtomicUsize = AtomicUsize::new(0);
        static SECOND: AtomicUsize = AtomicUsize::new(0);
        fn first() {
            FIRST.fetch_add(1, Ordering::SeqCst);
        }
        fn second() {
            SECOND.fetch_add(1, Ordering::SeqCst);
        }
        let (ctrl_c, mut watches) = (AtomicBool::new(false), Watches::new());
        let (a, b) = (flag(), flag());
        // A scan, then a second in the same process, as a rescan that falls
        // back to a full scan runs them.
        let id = watches.arm(&ctrl_c, &a, first);
        watches.stand_down(&ctrl_c, id);
        let id = watches.arm(&ctrl_c, &b, second);
        // A Ctrl-C, which the watcher takes.
        ctrl_c.store(true, Ordering::SeqCst);
        watches.route(&ctrl_c);
        assert!(set(&b) && !set(&a));
        assert_eq!(
            (FIRST.load(Ordering::SeqCst), SECOND.load(Ordering::SeqCst)),
            (0, 1)
        );
        // Taken once: woken again, the watcher finds nothing to take.
        watches.route(&ctrl_c);
        assert_eq!(SECOND.load(Ordering::SeqCst), 1);
        // Once the second stands down, a Ctrl-C sets its flag, for its save,
        // and calls nothing.
        watches.stand_down(&ctrl_c, id);
        b.store(false, Ordering::SeqCst);
        ctrl_c.store(true, Ordering::SeqCst);
        watches.route(&ctrl_c);
        assert!(set(&b) && !set(&a));
        assert_eq!(
            (FIRST.load(Ordering::SeqCst), SECOND.load(Ordering::SeqCst)),
            (0, 1)
        );
    }

    #[test]
    fn p5_walk_15_a_ctrl_c_before_the_first_arm_reaches_the_first_walk() {
        static CALLED: AtomicUsize = AtomicUsize::new(0);
        fn called() {
            CALLED.fetch_add(1, Ordering::SeqCst);
        }
        let (ctrl_c, mut watches) = (AtomicBool::new(false), Watches::new());
        // The process's first walk: a Ctrl-C after the handler is installed
        // and before the walk is armed. The arm leaves it for the watcher,
        // which takes it to the walk.
        ctrl_c.store(true, Ordering::SeqCst);
        let a = flag();
        let id = watches.arm(&ctrl_c, &a, called);
        assert!(set(&ctrl_c) && !set(&a));
        watches.route(&ctrl_c);
        assert!(!set(&ctrl_c) && set(&a));
        assert_eq!(CALLED.load(Ordering::SeqCst), 1);
        // Taken once.
        watches.route(&ctrl_c);
        watches.stand_down(&ctrl_c, id);
        assert_eq!(CALLED.load(Ordering::SeqCst), 1);
        // Or the walk ends before the watcher wakes: the stand-down takes it
        // to the walk.
        let (ctrl_c, mut watches) = (AtomicBool::new(false), Watches::new());
        ctrl_c.store(true, Ordering::SeqCst);
        let b = flag();
        let id = watches.arm(&ctrl_c, &b, called);
        watches.stand_down(&ctrl_c, id);
        assert!(!set(&ctrl_c) && set(&b));
        assert_eq!(CALLED.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn p5_walk_15_a_ctrl_c_before_an_arm_is_not_the_new_walks() {
        static CALLED: AtomicUsize = AtomicUsize::new(0);
        fn called() {
            CALLED.fetch_add(1, Ordering::SeqCst);
        }
        let (ctrl_c, mut watches) = (AtomicBool::new(false), Watches::new());
        let (a, b) = (flag(), flag());
        let id = watches.arm(&ctrl_c, &a, called);
        watches.stand_down(&ctrl_c, id);
        // A Ctrl-C between a stand-down and the next arm, which the watcher
        // has not taken yet: the arm takes it to the walk stood down, not
        // to the new one, and the watcher, woken late, finds nothing.
        ctrl_c.store(true, Ordering::SeqCst);
        let id = watches.arm(&ctrl_c, &b, called);
        assert!(set(&a) && !set(&b));
        watches.route(&ctrl_c);
        assert!(!set(&b));
        assert_eq!(CALLED.load(Ordering::SeqCst), 0);
        watches.stand_down(&ctrl_c, id);
        assert_eq!(CALLED.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn p5_walk_15_a_ctrl_c_before_a_stand_down_reaches_the_walk() {
        static CALLED: AtomicUsize = AtomicUsize::new(0);
        fn called() {
            CALLED.fetch_add(1, Ordering::SeqCst);
        }
        let (ctrl_c, mut watches) = (AtomicBool::new(false), Watches::new());
        let a = flag();
        let id = watches.arm(&ctrl_c, &a, called);
        // A Ctrl-C while the walk is armed, which the watcher has not taken
        // when the walk ends: the stand-down takes it to the walk.
        ctrl_c.store(true, Ordering::SeqCst);
        watches.stand_down(&ctrl_c, id);
        assert!(set(&a));
        assert_eq!(CALLED.load(Ordering::SeqCst), 1);
        watches.route(&ctrl_c);
        assert_eq!(CALLED.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn p5_walk_15_a_ctrl_c_reaches_every_walk_armed_and_only_those() {
        static FIRST: AtomicUsize = AtomicUsize::new(0);
        static SECOND: AtomicUsize = AtomicUsize::new(0);
        fn first() {
            FIRST.fetch_add(1, Ordering::SeqCst);
        }
        fn second() {
            SECOND.fetch_add(1, Ordering::SeqCst);
        }
        let calls = || (FIRST.load(Ordering::SeqCst), SECOND.load(Ordering::SeqCst));
        let (ctrl_c, mut watches) = (AtomicBool::new(false), Watches::new());
        let (a, b) = (flag(), flag());
        // Two scans at once, as parallel tests run them.
        let first_id = watches.arm(&ctrl_c, &a, first);
        let second_id = watches.arm(&ctrl_c, &b, second);
        ctrl_c.store(true, Ordering::SeqCst);
        watches.route(&ctrl_c);
        assert!(set(&a) && set(&b));
        assert_eq!(calls(), (1, 1));
        // The later one stands down while the first goes on: a Ctrl-C
        // reaches the first alone, and not the save after the second.
        watches.stand_down(&ctrl_c, second_id);
        a.store(false, Ordering::SeqCst);
        b.store(false, Ordering::SeqCst);
        ctrl_c.store(true, Ordering::SeqCst);
        watches.route(&ctrl_c);
        assert!(set(&a) && !set(&b));
        assert_eq!(calls(), (2, 1));
        // A stand-down of a walk not armed, or twice, changes nothing.
        watches.stand_down(&ctrl_c, second_id);
        assert_eq!(watches.armed.len(), 1);
        watches.stand_down(&ctrl_c, first_id);
        assert!(watches.armed.is_empty());
        assert!(
            watches
                .last
                .as_ref()
                .is_some_and(|last| Arc::ptr_eq(last, &a))
        );
    }
}
