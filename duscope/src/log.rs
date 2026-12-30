//! The stderr logger behind the `log` facade.
//!
//! A filter in `RUST_LOG`'s grammar picks the records: comma-separated
//! directives, each a level (`debug`), a target (`duscope_walk`, every
//! level) or both (`duscope_walk=trace`); a target covers its submodules,
//! the longest match wins, and a directive that is neither is ignored. The
//! filter is `-q`, `-v`, `-vv` or `--debug` when one is given, else
//! `DUSCOPE_LOG`, else `RUST_LOG`, else warnings and errors. Records go to
//! stderr, never stdout; a release build never logs `trace`.
//!
//! A thread of the logger's own writes them ([`Lines`]), so that no thread
//! that logs waits on a stderr nobody reads: an MCP client may leave the
//! server's stderr unread, and once the pipe was full, a warning about one
//! of its lines had stopped the server reading the next. A record waits for
//! its line to be written, as it did when it wrote it itself, so the lines
//! keep their order among the other lines written to stderr, but for at most
//! [`PATIENCE`]. Then stderr counts as stalled: records are kept, without
//! waiting, up to [`MAX_QUEUED_BYTES`], and dropped past that, until stderr
//! takes them all; a line then says how many were dropped.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use log::{Level, LevelFilter, Log, Metadata, Record};

use crate::out::stderr_line;

/// The name of the thread that writes the records.
const WRITER_THREAD: &str = "duscope-log";

/// The most a record waits for stderr to take its line, after which stderr
/// counts as stalled until it has taken every line kept.
const PATIENCE: Duration = Duration::from_secs(1);

/// The most the records kept while stderr is stalled hold, in bytes: about
/// as much again as a pipe holds.
const MAX_QUEUED_BYTES: usize = 64 * 1024;

/// The target of the `-vv` figures (per volume, per worker), which `-v`
/// leaves out.
pub const DETAIL: &str = "duscope::detail";

/// How much the verbosity flags ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verbosity {
    /// `-q`: errors only.
    Quiet,
    /// No flag: the environment's filter, or warnings and errors.
    Normal,
    /// `-v`: phase timings.
    Verbose,
    /// `-vv`: phase timings, per volume and per worker.
    VeryVerbose,
    /// `--debug`: everything, each directory's errors as they happen.
    Debug,
}

impl Verbosity {
    /// The filter a flag stands for; `None` without one.
    fn filter(self) -> Option<String> {
        match self {
            Verbosity::Quiet => Some("error".to_owned()),
            Verbosity::Normal => None,
            Verbosity::Verbose => Some("info".to_owned()),
            Verbosity::VeryVerbose => Some(format!("info,{DETAIL}=debug")),
            Verbosity::Debug => Some("debug".to_owned()),
        }
    }
}

/// A parsed filter: a default level and per-target levels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    default: LevelFilter,
    targets: Vec<(String, LevelFilter)>,
}

impl Filter {
    /// Parses `spec`; with no level directive the default is `warn`. Of
    /// two directives for one target, or two levels, the last wins.
    pub fn parse(spec: &str) -> Filter {
        let mut filter = Filter {
            default: LevelFilter::Warn,
            targets: Vec::new(),
        };
        for directive in spec.split(',').map(str::trim).filter(|d| !d.is_empty()) {
            let (target, level) = match directive.split_once('=') {
                Some((target, level)) => match level.trim().parse() {
                    Ok(level) => (target.trim(), level),
                    Err(_) => continue,
                },
                None => match directive.parse() {
                    Ok(level) => {
                        filter.default = level;
                        continue;
                    }
                    Err(_) => (directive, LevelFilter::Trace),
                },
            };
            // The last directive for a target wins, as env_logger has it.
            filter.targets.retain(|(given, _)| given != target);
            filter.targets.push((target.to_owned(), level));
        }
        // Longest first, so the most specific target matches first.
        filter
            .targets
            .sort_by_key(|(target, _)| std::cmp::Reverse(target.len()));
        filter
    }

    /// The level `target` logs at.
    pub fn level(&self, target: &str) -> LevelFilter {
        let covers = |prefix: &str| {
            target == prefix
                || target
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with("::"))
        };
        let level = self
            .targets
            .iter()
            .find(|(prefix, _)| covers(prefix))
            .map_or(self.default, |&(_, level)| level);
        release_cap(level)
    }

    /// The most any target logs.
    fn max(&self) -> LevelFilter {
        let most = self
            .targets
            .iter()
            .map(|&(_, level)| level)
            .fold(self.default, Ord::max);
        release_cap(most)
    }
}

/// `level`, but at most `debug` in a release build.
fn release_cap(level: LevelFilter) -> LevelFilter {
    if cfg!(debug_assertions) {
        level
    } else {
        level.min(LevelFilter::Debug)
    }
}

/// The filter for `verbosity` and the environment `env` reads.
pub fn filter(verbosity: Verbosity, env: impl Fn(&str) -> Option<String>) -> Filter {
    let set = |name: &str| env(name).filter(|v| !v.trim().is_empty());
    let spec = verbosity
        .filter()
        .or_else(|| set("DUSCOPE_LOG"))
        .or_else(|| set("RUST_LOG"))
        .unwrap_or_default();
    Filter::parse(&spec)
}

/// The logger: one line per record on stderr.
#[derive(Debug)]
struct StderrLogger {
    filter: Filter,
    /// The lines for the writer thread, started with the first record;
    /// `None` when it could not start, and each record is written where it
    /// is logged, as before.
    lines: OnceLock<Option<Arc<Lines>>>,
}

impl Log for StderrLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.filter.level(metadata.target())
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            let line = line(record.level(), record.target(), &record.args().to_string());
            match self.lines.get_or_init(start_writer) {
                Some(lines) => lines.send(line),
                None => stderr_line(&line),
            }
        }
    }

    fn flush(&self) {
        if let Some(Some(lines)) = self.lines.get() {
            lines.flush();
        }
    }
}

/// Starts the thread that writes the records to stderr.
fn start_writer() -> Option<Arc<Lines>> {
    let lines = Arc::new(Lines::new(PATIENCE, MAX_QUEUED_BYTES));
    let writer = Arc::clone(&lines);
    std::thread::Builder::new()
        .name(WRITER_THREAD.to_owned())
        .spawn(move || writer.write_all(stderr_line))
        .ok()
        .map(|_| lines)
}

/// The records on their way to stderr: what the threads that log hand the
/// writer thread, which writes them in order.
#[derive(Debug)]
struct Lines {
    queue: Mutex<Queue>,
    /// Signalled when a line is queued.
    queued: Condvar,
    /// Signalled when a line was written.
    written: Condvar,
    patience: Duration,
    max_bytes: usize,
}

/// The lines not yet written, and what became of the others.
#[derive(Debug, Default)]
struct Queue {
    /// The lines not yet written but the one being written.
    lines: VecDeque<String>,
    /// The bytes of `lines` and of the line being written.
    bytes: usize,
    /// How many lines were ever queued.
    sent: u64,
    /// How many of them were written.
    done: u64,
    /// How many records were dropped since a line last said so.
    dropped: u64,
    /// Whether a record waited [`PATIENCE`] for its line and stderr has not
    /// taken every line since: no record waits meanwhile.
    stalled: bool,
}

/// The line that says `dropped` records were dropped.
fn dropped_line(dropped: u64) -> String {
    line(
        Level::Warn,
        "duscope",
        &format!("dropped {dropped} log records: stderr was not read"),
    )
}

/// The queue, poisoned or not: a thread that panicked holding it left it
/// whole, since each change to it is made at once.
fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Lines {
    fn new(patience: Duration, max_bytes: usize) -> Lines {
        Lines {
            queue: Mutex::new(Queue::default()),
            queued: Condvar::new(),
            written: Condvar::new(),
            patience,
            max_bytes,
        }
    }

    /// Hands `line` to the writer, and waits until it is written, for at
    /// most the patience, unless stderr is stalled. It is dropped when the
    /// lines kept would hold more than the most, unless none is kept.
    fn send(&self, line: String) {
        let mut queue = lock(&self.queue);
        if queue.bytes > 0 && queue.bytes.saturating_add(line.len()) > self.max_bytes {
            queue.dropped += 1;
            return;
        }
        queue.bytes += line.len();
        queue.lines.push_back(line);
        queue.sent += 1;
        let mine = queue.sent;
        self.queued.notify_one();
        if queue.stalled {
            return;
        }
        let (mut queue, _) = self
            .written
            .wait_timeout_while(queue, self.patience, |queue| queue.done < mine)
            .unwrap_or_else(PoisonError::into_inner);
        if queue.done < mine {
            queue.stalled = true;
        }
    }

    /// Waits until every line sent is written, for at most the patience,
    /// unless stderr is stalled.
    fn flush(&self) {
        let queue = lock(&self.queue);
        if !queue.stalled {
            let _ = self
                .written
                .wait_timeout_while(queue, self.patience, |queue| queue.done < queue.sent);
        }
    }

    /// The writer thread: writes each line with `write`, in order, for the
    /// rest of the process; once it has written every line kept, and records
    /// were dropped, a line saying how many, queued as any line is, so that
    /// a flush waits for it too.
    fn write_all(&self, mut write: impl FnMut(&str)) {
        loop {
            let mut queue = self
                .queued
                .wait_while(lock(&self.queue), |queue| queue.lines.is_empty())
                .unwrap_or_else(PoisonError::into_inner);
            let Some(line) = queue.lines.pop_front() else {
                continue;
            };
            drop(queue);
            write(&line);
            let mut queue = lock(&self.queue);
            queue.bytes = queue.bytes.saturating_sub(line.len());
            queue.done += 1;
            if queue.lines.is_empty() {
                queue.stalled = false;
                let dropped = std::mem::take(&mut queue.dropped);
                if dropped > 0 {
                    let line = dropped_line(dropped);
                    queue.bytes += line.len();
                    queue.lines.push_back(line);
                    queue.sent += 1;
                }
            }
            drop(queue);
            self.written.notify_all();
        }
    }
}

/// A record as it is written: `duscope: <message>` for the figures people
/// asked for with `-v` and `-vv`, the level before the message otherwise,
/// and the target too at `debug` and `trace`, which a filter can name.
fn line(level: Level, target: &str, message: &str) -> String {
    if target == DETAIL {
        return format!("duscope: {message}");
    }
    match level {
        Level::Info => format!("duscope: {message}"),
        Level::Error | Level::Warn => {
            format!(
                "duscope: {}: {message}",
                level.as_str().to_ascii_lowercase()
            )
        }
        Level::Debug | Level::Trace => format!(
            "duscope: {}: {target}: {message}",
            level.as_str().to_ascii_lowercase()
        ),
    }
}

/// Installs the logger with `filter`, for the rest of the process. A second
/// call changes nothing.
pub fn init(filter: Filter) {
    let max = filter.max();
    let logger = StderrLogger {
        filter,
        lines: OnceLock::new(),
    };
    if log::set_logger(Box::leak(Box::new(logger))).is_ok() {
        log::set_max_level(max);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread;
    use std::time::Duration;

    use log::{Level, LevelFilter};

    use super::{DETAIL, Filter, Lines, Verbosity, filter, line, lock};

    /// How long a test waits for what should come at once before it fails.
    const GIVE_UP: Duration = Duration::from_secs(60);

    /// A stderr the test opens and closes: while closed, a write waits.
    #[derive(Clone, Default)]
    struct Gate(Arc<(Mutex<bool>, Condvar)>);

    impl Gate {
        fn open(&self) {
            *self.0.0.lock().unwrap() = true;
            self.0.1.notify_all();
        }

        fn pass(&self) {
            let (open, opened) = &*self.0;
            drop(
                opened
                    .wait_while(open.lock().unwrap(), |open| !*open)
                    .unwrap(),
            );
        }
    }

    /// `lines`' writer thread, writing through `gate` to the receiver.
    fn writer(lines: &Arc<Lines>, gate: &Gate) -> mpsc::Receiver<String> {
        let (sent, received) = mpsc::channel();
        let (lines, gate) = (Arc::clone(lines), gate.clone());
        thread::spawn(move || {
            lines.write_all(|line| {
                gate.pass();
                sent.send(line.to_owned()).unwrap();
            });
        });
        received
    }

    /// P5-MCP-04: while stderr takes the lines, a record returns once its
    /// line is written, so the lines keep their order among other writes.
    #[test]
    fn p5_mcp_04_a_record_returns_once_its_line_is_written() {
        let lines = Arc::new(Lines::new(GIVE_UP, 1000));
        let gate = Gate::default();
        gate.open();
        let received = writer(&lines, &gate);
        for i in 0..100 {
            lines.send(format!("line {i}"));
            assert_eq!(received.try_recv(), Ok(format!("line {i}")));
        }
        lines.flush();
        assert!(received.try_recv().is_err());
    }

    /// P5-MCP-04: a stderr nobody reads holds a record up for the patience
    /// once, then none: the records are kept up to the most, the others
    /// dropped, and once stderr takes the lines again a line says how many
    /// were dropped, and records wait for their lines again.
    #[test]
    fn p5_mcp_04_a_stalled_stderr_holds_no_record_up_and_says_what_it_dropped() {
        let lines = Arc::new(Lines::new(Duration::from_millis(50), 1000));
        let gate = Gate::default();
        let received = writer(&lines, &gate);
        let (done, finished) = mpsc::channel();
        let sender = Arc::clone(&lines);
        thread::spawn(move || {
            // Ten bytes each: a hundred fit in 1,000.
            for i in 0..200 {
                sender.send(format!("line {i:05}"));
            }
            done.send(()).unwrap();
        });
        finished
            .recv_timeout(GIVE_UP)
            .expect("a record waited on the stalled stderr");
        assert!(received.try_recv().is_err());
        gate.open();
        for i in 0..100 {
            assert_eq!(received.recv_timeout(GIVE_UP), Ok(format!("line {i:05}")));
        }
        assert_eq!(
            received.recv_timeout(GIVE_UP),
            Ok("duscope: warn: dropped 100 log records: stderr was not read".to_owned())
        );
        lines.send("after".to_owned());
        assert_eq!(received.recv_timeout(GIVE_UP), Ok("after".to_owned()));
        assert!(received.try_recv().is_err());
    }

    /// P5-MCP-04: the line that says how many records were dropped is
    /// queued as any line is, so that a flush waits for it: a process that
    /// ends once it has flushed its log does not lose it.
    #[test]
    fn p5_mcp_04_a_flush_waits_for_the_line_that_says_what_was_dropped() {
        let lines = Arc::new(Lines::new(Duration::from_millis(50), 25));
        let (gate, last) = (Gate::default(), Gate::default());
        let (sent, received) = mpsc::channel();
        let (writer, first, then) = (Arc::clone(&lines), gate.clone(), last.clone());
        thread::spawn(move || {
            writer.write_all(|line| {
                if line.starts_with("duscope: ") {
                    sent.send("held".to_owned()).unwrap();
                    then.pass();
                } else {
                    first.pass();
                }
                sent.send(line.to_owned()).unwrap();
            });
        });
        // Ten bytes each: two fit in 25, and the first stalls stderr.
        for i in 0..3 {
            lines.send(format!("line {i:05}"));
        }
        gate.open();
        for expected in ["line 00000", "line 00001", "held"] {
            assert_eq!(received.recv_timeout(GIVE_UP), Ok(expected.to_owned()));
        }
        {
            let queue = lock(&lines.queue);
            assert!(
                queue.done < queue.sent,
                "a flush would not wait for the line"
            );
        }
        last.open();
        lines.flush();
        assert_eq!(
            received.try_recv(),
            Ok("duscope: warn: dropped 1 log records: stderr was not read".to_owned())
        );
    }

    #[test]
    fn p2_core_02_the_filter_reads_rust_logs_grammar() {
        let f =
            Filter::parse("info, duscope_walk=debug, duscope_walk::platform=off, nonsense=loud");
        assert_eq!(f.level("duscope::verbs::scan"), LevelFilter::Info);
        assert_eq!(f.level("duscope_walk"), LevelFilter::Debug);
        assert_eq!(f.level("duscope_walk::lib"), LevelFilter::Debug);
        assert_eq!(f.level("duscope_walk::platform::linux"), LevelFilter::Off);
        // A target covers its submodules only, not names it prefixes.
        assert_eq!(f.level("duscope_walker"), LevelFilter::Info);
        // A bare target is every level of it.
        let bare = Filter::parse("duscope_core");
        assert_eq!(
            bare.level("duscope_core::rollup"),
            LevelFilter::Trace.min(cap())
        );
        assert_eq!(bare.level("duscope"), LevelFilter::Warn);
        assert_eq!(Filter::parse("").level("x"), LevelFilter::Warn);
    }

    /// What a build logs at most: `trace` only in a debug build.
    fn cap() -> LevelFilter {
        if cfg!(debug_assertions) {
            LevelFilter::Trace
        } else {
            LevelFilter::Debug
        }
    }

    #[test]
    fn p2_core_02_a_flag_beats_duscope_log_which_beats_rust_log() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        let both: &[(&str, &str)] = &[("DUSCOPE_LOG", "debug"), ("RUST_LOG", "error")];
        assert_eq!(
            filter(Verbosity::Normal, env(both)).level("duscope"),
            LevelFilter::Debug
        );
        assert_eq!(
            filter(Verbosity::Normal, env(&[("RUST_LOG", "error")])).level("duscope"),
            LevelFilter::Error
        );
        // An empty DUSCOPE_LOG is unset.
        let empty: &[(&str, &str)] = &[("DUSCOPE_LOG", " "), ("RUST_LOG", "info")];
        assert_eq!(
            filter(Verbosity::Normal, env(empty)).level("duscope"),
            LevelFilter::Info
        );
        assert_eq!(
            filter(Verbosity::Quiet, env(both)).level("duscope"),
            LevelFilter::Error
        );
        assert_eq!(
            filter(Verbosity::Verbose, env(both)).level("duscope"),
            LevelFilter::Info
        );
        let vv = filter(Verbosity::VeryVerbose, env(both));
        assert_eq!(vv.level("duscope::verbs::scan"), LevelFilter::Info);
        assert_eq!(vv.level(DETAIL), LevelFilter::Debug);
        assert_eq!(
            filter(Verbosity::Debug, env(&[])).level("duscope_walk"),
            LevelFilter::Debug
        );
        assert_eq!(
            filter(Verbosity::Normal, env(&[])).level("duscope"),
            LevelFilter::Warn
        );
    }

    #[test]
    fn p2_core_02_records_read_duscope_level_message() {
        assert_eq!(
            line(Level::Info, "duscope", "walk: 1 s"),
            "duscope: walk: 1 s"
        );
        assert_eq!(
            line(Level::Debug, DETAIL, "workers: 4"),
            "duscope: workers: 4"
        );
        assert_eq!(line(Level::Warn, "duscope_walk", "x"), "duscope: warn: x");
        assert_eq!(
            line(Level::Debug, "duscope::verbs::scan", "/t/a: denied"),
            "duscope: debug: duscope::verbs::scan: /t/a: denied"
        );
    }

    /// Of two directives for one target the last wins, as `env_logger`,
    /// whose grammar the filter reads, takes it; the longest target still
    /// matches first, wherever it stands.
    #[test]
    fn p5_cli_12a_of_two_directives_for_one_target_the_last_wins() {
        let f = Filter::parse("duscope_walk=debug,duscope_walk=error");
        assert_eq!(f.level("duscope_walk::lib"), LevelFilter::Error);
        let f = Filter::parse("duscope_walk=error, duscope_walk");
        assert_eq!(f.level("duscope_walk"), LevelFilter::Trace.min(cap()));
        let f = Filter::parse("duscope_walk::platform=off,duscope_walk=debug,duscope_walk=info");
        assert_eq!(f.level("duscope_walk::platform::linux"), LevelFilter::Off);
        assert_eq!(f.level("duscope_walk"), LevelFilter::Info);
        // A level alone: the last too.
        assert_eq!(Filter::parse("debug,error").level("x"), LevelFilter::Error);
    }
}
