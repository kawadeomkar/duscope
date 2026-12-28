//! SIGINT: a handler that records Ctrl-C and wakes a thread through a pipe;
//! the process's one watcher, which takes each Ctrl-C to the walks armed
//! when it came ([`watch`]); the calls a program with a waiting thread of
//! its own makes instead ([`cancel_on_interrupt`], [`wait_for_interrupt`],
//! [`stand_down`]); and the action the handler replaced, which a program
//! that cannot wait for it puts back.
//!
//! SIGTERM and SIGHUP, while a save is armed ([`watch_save`]): a second
//! handler records them and wakes the same watcher through the same pipe,
//! which takes each to the saves armed, as it takes SIGINT to them too; once
//! the last save stands down, each gets back the action it replaced. And the
//! process's end as one of the three asks ([`end_by`]): its default action
//! put back, the signal raised again.

use std::io;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use crate::Ending;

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

/// SIGTERM and SIGHUP, recorded by their handler ([`on_ending`]) and not
/// yet taken to the saves they reached ([`Watches::route_endings`]).
static TERM: AtomicBool = AtomicBool::new(false);
static HUP: AtomicBool = AtomicBool::new(false);

/// What a byte on the pipe means: SIGINT, a stand-down of the waiter API,
/// SIGTERM or SIGHUP. The watcher takes any byte as a wake-up; a thread in
/// [`wait_for_interrupt`] takes only the first as SIGINT.
const INTERRUPTED: u8 = b'i';
const STOOD_DOWN: u8 = b's';
const ENDED: u8 = b'e';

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

/// SIGTERM's and SIGHUP's handler, installed while a save is armed
/// ([`watch_save`]): records the signal and wakes the watcher, as
/// [`on_interrupt`] does for SIGINT. It never touches [`FLAG`], which is
/// SIGINT's alone.
extern "C" fn on_ending(signal: libc::c_int) {
    let pending = if signal == libc::SIGTERM { &TERM } else { &HUP };
    pending.store(true, Ordering::SeqCst);
    let saved = io::Error::last_os_error().raw_os_error().unwrap_or(0);
    wake(ENDED);
    // The interrupted code may be about to read errno.
    super::set_errno(saved);
}

/// The signal `ending` names.
fn number(ending: Ending) -> libc::c_int {
    match ending {
        Ending::Interrupt => libc::SIGINT,
        Ending::Terminate => libc::SIGTERM,
        Ending::HangUp => libc::SIGHUP,
    }
}

/// SIGTERM and SIGHUP, in the order [`Watches::replaced`] keeps their
/// earlier actions.
const ENDINGS: [libc::c_int; 2] = [libc::SIGTERM, libc::SIGHUP];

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

/// Opens the wake-up pipe once, for a save armed while SIGINT is ignored,
/// whose SIGTERM and SIGHUP still wake the watcher.
fn open_pipe_once() -> io::Result<()> {
    let _held = BEFORE.lock().unwrap_or_else(PoisonError::into_inner);
    open_pipe()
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

/// A save armed through [`watch_save`].
struct Saving {
    id: u64,
    flag: Arc<AtomicBool>,
    /// The first of SIGINT, SIGTERM and SIGHUP that reached it.
    ending: Option<Ending>,
}

/// Who a Ctrl-C reaches: the walks armed when it came, or, with none armed,
/// the walk that stood down last; and the saves armed when it came. Who
/// SIGTERM and SIGHUP reach: the saves armed when each came, and the walks
/// armed then, whose flags alone they set.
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
    /// The saves armed now, in the order they were armed.
    saves: Vec<Saving>,
    /// SIGTERM's and SIGHUP's actions before [`on_ending`] replaced them,
    /// in [`ENDINGS`]' order, while a save is armed: `None` for one not
    /// replaced (ignored, as `nohup` leaves SIGHUP).
    replaced: [Option<libc::sigaction>; 2],
}

impl Watches {
    const fn new() -> Watches {
        Watches {
            running: false,
            next: 0,
            armed: Vec::new(),
            last: None,
            saves: Vec::new(),
            replaced: [None, None],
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
    /// the watcher, which takes it to that walk. Each save armed has its
    /// flag set too, before any walk's action is called; one that comes
    /// while nothing is armed and no walk has stood down, after a save
    /// stood down, is left for the watcher, which ends the process by it
    /// ([`Watches::unclaimed`]).
    fn route(&mut self, ctrl_c: &AtomicBool) {
        if self.armed.is_empty() && self.saves.is_empty() && self.last.is_none() {
            return;
        }
        if !ctrl_c.swap(false, Ordering::SeqCst) {
            return;
        }
        for save in &mut self.saves {
            save.flag.store(true, Ordering::SeqCst);
            save.ending.get_or_insert(Ending::Interrupt);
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

    /// Takes the SIGTERM and SIGHUP `term` and `hup` hold, if any, to the
    /// saves armed, each recording the first signal that reached it, and
    /// sets the flags of the walks armed, calling nothing. With no save
    /// armed they are left for the watcher, which ends the process by
    /// them ([`Watches::unclaimed`]): they came after the last save's own
    /// look ([`Watches::stand_down_save`]).
    fn route_endings(&mut self, term: &AtomicBool, hup: &AtomicBool) {
        if self.saves.is_empty() {
            return;
        }
        for (pending, ending) in [(term, Ending::Terminate), (hup, Ending::HangUp)] {
            if !pending.swap(false, Ordering::SeqCst) {
                continue;
            }
            for save in &mut self.saves {
                save.flag.store(true, Ordering::SeqCst);
                save.ending.get_or_insert(ending);
            }
            for armed in &self.armed {
                armed.flag.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Arms a save, whose id it returns: SIGINT, SIGTERM and SIGHUP from now
    /// on set `flag`. The signals that came before are taken first, to who
    /// was armed then.
    fn arm_save(
        &mut self,
        (ctrl_c, term, hup): (&AtomicBool, &AtomicBool, &AtomicBool),
        flag: &Arc<AtomicBool>,
    ) -> u64 {
        self.route(ctrl_c);
        self.route_endings(term, hup);
        let id = self.next;
        self.next += 1;
        self.saves.push(Saving {
            id,
            flag: Arc::clone(flag),
            ending: None,
        });
        id
    }

    /// Stands the save `id` down, once the signals that came before are
    /// taken to it: the first that reached it. The last save stood down
    /// gives SIGTERM and SIGHUP back the actions they had.
    fn stand_down_save(
        &mut self,
        (ctrl_c, term, hup): (&AtomicBool, &AtomicBool, &AtomicBool),
        id: u64,
    ) -> Option<Ending> {
        self.route(ctrl_c);
        self.route_endings(term, hup);
        let at = self.saves.iter().position(|save| save.id == id)?;
        let save = self.saves.remove(at);
        if self.saves.is_empty() {
            give_back(&mut self.replaced);
        }
        save.ending
    }

    /// The signal nothing armed can take, which the watcher ends the process
    /// by: a SIGTERM or SIGHUP that came after the last save's own look,
    /// while no save is armed; a SIGINT that came while nothing is armed
    /// and no walk has stood down, once a save has been (a process that
    /// armed only saves, such as the MCP server, whose SIGINT then has the
    /// effect its default action has). One that comes before anything was
    /// armed stays the first walk's, as [`Watches::route`] says.
    fn unclaimed(
        &self,
        ctrl_c: &AtomicBool,
        term: &AtomicBool,
        hup: &AtomicBool,
    ) -> Option<Ending> {
        if !self.saves.is_empty() {
            return None;
        }
        if term.load(Ordering::SeqCst) {
            return Some(Ending::Terminate);
        }
        if hup.load(Ordering::SeqCst) {
            return Some(Ending::HangUp);
        }
        let idle = self.next > 0 && self.armed.is_empty() && self.last.is_none();
        (idle && ctrl_c.load(Ordering::SeqCst)).then_some(Ending::Interrupt)
    }
}

/// The pending signals the process's handlers record.
fn pending() -> (
    &'static AtomicBool,
    &'static AtomicBool,
    &'static AtomicBool,
) {
    (&CTRL_C, &TERM, &HUP)
}

/// Replaces SIGTERM's and SIGHUP's actions with [`on_ending`], keeping each
/// in `replaced`; one ignored stays ignored. On a failure the actions
/// replaced are given back.
fn take_endings(replaced: &mut [Option<libc::sigaction>; 2]) -> io::Result<()> {
    for (signal, kept) in ENDINGS.into_iter().zip(replaced.iter_mut()) {
        // SAFETY: `sigaction` is plain data, for which all-zero bytes are a
        // valid value.
        let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: a null new action only reads the current one into
        // `current`, which lives through the call.
        if unsafe { libc::sigaction(signal, ptr::null(), &raw mut current) } != 0 {
            let error = io::Error::last_os_error();
            give_back(replaced);
            return Err(error);
        }
        if current.sa_sigaction == libc::SIG_IGN {
            continue;
        }
        // SAFETY: as above; the fields that matter are set below.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = on_ending as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: `sa_mask` is a valid `sigset_t` for `sigemptyset` to clear,
        // and `action` lives through the `sigaction` call, which copies it.
        let installed = unsafe {
            libc::sigemptyset(&raw mut action.sa_mask);
            libc::sigaction(signal, &raw const action, ptr::null_mut())
        };
        if installed != 0 {
            let error = io::Error::last_os_error();
            give_back(replaced);
            return Err(error);
        }
        *kept = Some(current);
    }
    Ok(())
}

/// Gives SIGTERM and SIGHUP back the actions `replaced` keeps, emptying it.
fn give_back(replaced: &mut [Option<libc::sigaction>; 2]) {
    for (signal, kept) in ENDINGS.into_iter().zip(replaced.iter_mut()) {
        if let Some(action) = kept.take() {
            // SAFETY: `action` is the action sigaction(2) returned for
            // `signal`, a valid one to install again, and lives through the
            // call, which copies it.
            unsafe { libc::sigaction(signal, &raw const action, ptr::null_mut()) };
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

/// A save armed for SIGINT, SIGTERM and SIGHUP
/// ([`watch_save`](crate::watch_save)); dropping it stands the save down,
/// as [`SaveWatch::stand_down`] does.
#[derive(Debug)]
#[must_use = "dropping it stands the save down"]
pub struct SaveWatch {
    id: Option<u64>,
}

impl SaveWatch {
    /// Stands the save down: the first of the three signals that reached it
    /// while it was armed, if any.
    pub fn stand_down(mut self) -> Option<Ending> {
        let id = self.id.take()?;
        watches().stand_down_save(pending(), id)
    }
}

impl Drop for SaveWatch {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            watches().stand_down_save(pending(), id);
        }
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
        if !install(|| ptr::from_ref(&CTRL_C).cast_mut())? || !start(&mut watches) {
            return Ok(None);
        }
    }
    let id = watches.arm(&CTRL_C, flag, action);
    Ok(Some(InterruptWatch { id }))
}

/// Starts the process's one watcher, the pipe open: whether it runs. Where
/// it cannot start, no thread would take a Ctrl-C to a walk, and a read of
/// a pipe or a terminal, which the kernel restarts after the handler, might
/// never end: SIGINT gets its earlier action back, one sigaction(2)
/// returned and so does not refuse.
fn start(watches: &mut Watches) -> bool {
    let fd = WAIT.load(Ordering::Acquire);
    let started = thread::Builder::new()
        .name("interrupt".to_owned())
        .spawn(move || watcher(fd));
    if started.is_err() {
        let _ = restore();
        return false;
    }
    watches.running = true;
    true
}

/// Arms SIGINT, SIGTERM and SIGHUP for a save: until the guard stands down,
/// each sets `flag`, which the save polls, and the guard records the first
/// that came. They reach the process's one watcher as a Ctrl-C reaches it
/// ([`watch`]), which a save started where no walk did, its SIGINT handler
/// installed too, and which takes each to the saves armed when it came, and
/// sets the flags of the walks armed then: a SIGTERM or SIGHUP calls no
/// walk's action. SIGTERM and SIGHUP get [`on_ending`] while a save is
/// armed, and back the actions they had once the last stands down; SIGINT's
/// handler stays, as for a walk, and one that then finds nothing armed and
/// no walk stood down ends the process as its default action would
/// ([`Watches::unclaimed`]). A signal inherited ignored stays ignored.
/// `None`, arming nothing, when the watcher cannot start.
pub(crate) fn watch_save(flag: &Arc<AtomicBool>) -> io::Result<Option<SaveWatch>> {
    let mut watches = watches();
    if !watches.running {
        CTRL_C.store(false, Ordering::SeqCst);
        // SIGINT ignored, SIGTERM and SIGHUP still wake the watcher.
        install(|| ptr::from_ref(&CTRL_C).cast_mut())?;
        open_pipe_once()?;
        if !start(&mut watches) {
            return Ok(None);
        }
    }
    if watches.saves.is_empty() {
        take_endings(&mut watches.replaced)?;
    }
    let id = watches.arm_save(pending(), flag);
    Ok(Some(SaveWatch { id: Some(id) }))
}

/// Ends the process by `ending`'s signal, its default action put back and
/// the signal raised again on this thread, unblocked: the process ends as
/// that signal ends it by default, its status saying so (a shell reads
/// 128 plus its number: 130, 143, 129). Should it not end, which the
/// default actions of the three never fail to, it exits with that number.
pub(crate) fn end_by(ending: Ending) -> ! {
    let signal = number(ending);
    // SAFETY: `sigaction` and `sigset_t` are plain data, for which all-zero
    // bytes are valid values; `sigemptyset` and `sigaddset` fill sets that
    // live through the calls; `action` and `set` live through the
    // sigaction(2) and pthread_sigmask(3) calls, which copy them; raise(3)
    // takes a signal number.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = libc::SIG_DFL;
        libc::sigemptyset(&raw mut action.sa_mask);
        libc::sigaction(signal, &raw const action, ptr::null_mut());
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&raw mut set);
        libc::sigaddset(&raw mut set, signal);
        libc::pthread_sigmask(libc::SIG_UNBLOCK, &raw const set, ptr::null_mut());
        libc::raise(signal);
    }
    std::process::exit(128 + signal)
}

/// The process's one watcher, reading the pipe's read end `fd`: takes each
/// Ctrl-C to the walks and saves it reached, and each SIGTERM and SIGHUP to
/// the saves (and the walks' flags), for as long as the process runs; one
/// nothing armed can take ends the process ([`Watches::unclaimed`]). Should
/// the pipe fail, which it does not, SIGINT gets back the action the
/// handler replaced, and the next walk armed starts another watcher.
fn watcher(fd: libc::c_int) {
    while take(fd).is_ok() {
        let mut watches = watches();
        watches.route(&CTRL_C);
        watches.route_endings(&TERM, &HUP);
        if let Some(ending) = watches.unclaimed(&CTRL_C, &TERM, &HUP) {
            end_by(ending);
        }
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
