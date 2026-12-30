//! The crate's error enum.

/// Why an operation of the engine failed.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// A rule table (`classes.toml`, `caches.toml`, or a user's table)
    /// could not be read.
    #[error("{file}:{line}: {message}")]
    Rules {
        /// The table's file name.
        file: String,
        /// The 1-based line the problem is on.
        line: usize,
        /// What is wrong.
        message: String,
    },
    /// The configuration file is not valid.
    #[error("{file}:{line}: {message}")]
    Config {
        /// The file's path.
        file: String,
        /// The 1-based line the problem is on.
        line: usize,
        /// What is wrong.
        message: String,
    },
    /// The configuration file could not be read.
    #[error("{file}: {source}")]
    ConfigRead {
        /// The file's path.
        file: String,
        /// Why.
        source: std::io::Error,
    },
    /// An index could not be written.
    #[error("cannot write the index {file}: {message}")]
    IndexWrite {
        /// The index file's path.
        file: String,
        /// What failed.
        message: String,
    },
    /// An index write was stopped before it finished: the caller gave up
    /// on it, and no file is left.
    #[error("the index write was stopped before it finished, so nothing was saved")]
    IndexWriteStopped,
    /// A saved scan could not be read: not an index, or damaged.
    #[error("cannot read the index {file}: {message}")]
    IndexCorrupt {
        /// The index file's path.
        file: String,
        /// What failed.
        message: String,
        /// Whether the file claims pages it does not hold: refused as it
        /// opened for holding fewer than half of them, or a read stopped at
        /// a budget cut to those it holds. A sparse or planted file is
        /// such a file.
        budget_cut: bool,
    },
    /// A saved scan's file, or the directory of saved scans, that the
    /// system did not let duscope open or read: its permissions, the
    /// descriptor limit, a failing disk or a server gone, never what the
    /// file holds, which [`CoreError::IndexCorrupt`] answers. The message
    /// names the file or directory and the system's error.
    #[error("{message}")]
    IndexUnreadable {
        /// The file's, or the directory's, path.
        file: String,
        /// What failed, the path named in it.
        message: String,
        /// The kind of the system's error: `PermissionDenied` where its
        /// permissions refused it.
        kind: std::io::ErrorKind,
    },
    /// A saved scan was written in an index version this build cannot
    /// read.
    #[error("the index {file} is version {found}, which this duscope cannot read")]
    IndexVersion {
        /// The index file's path.
        file: String,
        /// The version it records.
        found: String,
    },
    /// No saved scan answers `--scan`.
    #[error("{0}")]
    ScanNotFound(String),
    /// The path a command names is there, but cannot be read: a `stat` of
    /// it failed other than for its absence.
    #[error("cannot read {}: {source}", path.display())]
    PathUnreadable {
        /// The path.
        path: std::path::PathBuf,
        /// Why.
        source: std::io::Error,
    },
    /// `--scan` was given something that is not a scan selector, or an id
    /// prefix more than one scan has.
    #[error("{0}")]
    Selector(String),
    /// The scan does not fit the arena's record fields.
    #[error("the scan is too large for the arena: {0}")]
    ArenaFull(&'static str),
    /// A query needs attributes the scan did not collect.
    #[error("{0} needs --attrs full, which this scan did not collect")]
    AttrsNotCollected(&'static str),
    /// `--cursor` is not a cursor, or not one of this scan and query.
    #[error("{0}")]
    InvalidCursor(String),
    /// `query --sql` refused the statement: not one read of the index's
    /// tables through the functions it allows, or past one of its limits.
    #[error("{0}")]
    SqlDenied(String),
    /// `query --sql` had no answer by its `--timeout`.
    #[error("{0}")]
    SqlTimeout(TimedOut),
    /// `query --sql` was given a statement `SQLite` cannot prepare.
    #[error("{0}")]
    SqlInvalid(String),
    /// An export's output could not be written.
    #[error("cannot write the export: {0}")]
    ExportWrite(#[from] std::io::Error),
    /// A file to import is not what its format says, or decompresses past
    /// the cap.
    #[error("{0}")]
    ImportInvalid(String),
    /// A file to import could not be read.
    #[error("cannot read the file to import: {0}")]
    ImportRead(std::io::Error),
    /// A handle this duscope did not issue, or that is not a handle.
    #[error("{0}")]
    HandleInvalid(String),
    /// A handle past its fifteen minutes.
    #[error("the handle has expired: handles hold for fifteen minutes")]
    HandleExpired,
    /// The key handles are signed with could not be read or made.
    #[error("the handle key {file}: {message}")]
    HandleKey {
        /// The key file.
        file: String,
        /// What is wrong with it.
        message: String,
        /// Whether the file is there but is no key this user alone holds,
        /// which a second read finds as it is; else it could not be read
        /// or made.
        malformed: bool,
    },
    /// What is at a path is not what its handle names: another device and
    /// inode, or the same changed since the saved scan, so not the entry
    /// `explain` examined. The message names the path and which.
    #[error("{0}")]
    PathChanged(String),
    /// A plan was stopped before it finished: the caller gave up on it.
    #[error("the plan was stopped before it finished")]
    PlanStopped,
    /// `clean` was given an item twice, or one inside another.
    #[error("{0}")]
    CleanOverlap(String),
    /// A directory an MCP tool call's delete plan holds open to measure it
    /// could not be held, for a reason other than its being replaced: the
    /// path cannot be listed, or the call holds as many directories as its
    /// share of the descriptor limit allows.
    #[error("cannot hold {path} open to measure it: {source}")]
    PlanHold {
        /// The item's path.
        path: String,
        /// Why.
        source: std::io::Error,
    },
    /// An index file outside the index directory that `--trust` does not
    /// name.
    #[error("the index {0} is outside the index directory, and --trust does not name it")]
    UntrustedIndex(String),
    /// The index directory's `scans` is a symbolic link, a link to nothing
    /// included: the saved scans it leads to are outside the index
    /// directory, so none is read or written there.
    #[error("{0} is a symbolic link, not the index directory's own folder of saved scans")]
    LinkedScans(String),
}

/// Why `query --sql` had no answer by its `--timeout`, of so many seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TimedOut {
    /// The statement ran past it.
    #[error("the statement ran past the {0} s --timeout")]
    Ran(u64),
    /// The statement never started: one answered earlier, at its own
    /// deadline, was still ending by then.
    #[error(
        "the statement did not run: an earlier statement, answered at its own deadline, was \
         still ending at this one's {0} s --timeout"
    )]
    Behind(u64),
}
