//! `query --sql`: one read-only statement over a saved scan, in a sandbox.
//!
//! Read-only is the connection's to enforce, not the statement's to grant:
//! `PRAGMA query_only` is one a statement could flip. The index is opened
//! read-only on its immutable URI with `SQLITE_DBCONFIG_DEFENSIVE`, an
//! untrusted schema, no triggers, views or attached databases, and
//! `SQLite`'s limits lowered; sorts and temporary tables stay
//! in memory, of which `SQLite` may hold 256 MiB. An authorizer allows a
//! `SELECT`, reads of the index's own tables ([`TABLES`]) and the functions
//! of [`FUNCTIONS`], and denies the rest: writes, `ATTACH`, `PRAGMA`,
//! transactions, other tables, views and triggers. The statement must be
//! one, of 100,000 bytes at most, and read-only (`sqlite3_stmt_readonly`).
//! It runs wrapped as `SELECT * FROM (…) LIMIT n + 1`, n being its rows'
//! limit: 25 for a statement without a `LIMIT` of its own, `--max-rows`
//! (10,000 at most) for one with, so that a row past n says the answer was
//! truncated.
//!
//! Its answer comes by `--timeout`, or a moment after: a progress handler
//! stops it at the deadline wherever its program loops, the functions whose
//! time grows with the product of their arguments' lengths are duscope's own
//! and look at the clock themselves or do not start past it (`functions`),
//! and the statement runs on a thread of its own, which the answer does not
//! wait for past the deadline, and whose connection is interrupted from the
//! deadline on, which stops what the progress handler cannot: the count of
//! a whole table (`count(*)`), which walks its pages in one step
//! (`deadline`). What still runs then, a function's call under way or the
//! rest of a row's columns, holds the memory it took until it ends: the
//! next statement waits for it, and so does every call of `duscope mcp`
//! ([`settled`]).
//!
//! Beside `SQLite`'s functions, `path(id)` is an entry's absolute path,
//! `human_size(bytes)` a size as tables show it (`412.3 GiB`), and
//! `under(id, root_id)` whether an entry is `root_id` or below it.
//! `:root_id` and `:root_last` name the entry the verb was asked about and
//! the last id below it; a statement that names another parameter, which
//! would read NULL (or one of theirs, as a `?1` after `:root_id` reads
//! `:root_id`), is refused.
//!
//! In an MCP tool call confined to roots none of which is `/`
//! (`crate::live::anything_outside`), a statement reads no `scan_meta`
//! ([`HIDDEN_IN_A_CALL`]).

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use rusqlite::config::DbConfig;
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::functions::{Context, FunctionFlags};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::limits::Limit;
use rusqlite::types::{Value, ValueRef};
use rusqlite::{Batch, Connection, ErrorCode, Statement};

use std::os::unix::ffi::OsStrExt;

pub use self::deadline::STATEMENT_THREAD;
use self::deadline::{Clock, Late, Statements, Unanswered, running};
use super::{TreeView, scaled};
use crate::envelope::{SqlResult, SqlValue};
use crate::index::Index;
use crate::{CoreError, TimedOut};

mod deadline;
mod functions;

/// The rows a statement without a `LIMIT` of its own returns at most.
pub const DEFAULT_LIMIT: usize = 25;

/// `--max-rows`' default, and its ceiling.
pub const MAX_ROWS: usize = 10_000;

/// `--timeout`'s default.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(5);

/// `--timeout`'s ceiling.
pub const MAX_TIMEOUT: Duration = Duration::from_secs(60);

// The memory `SQLite` may hold, sorts and temporary tables included, from
// the first statement on, `HEAP_LIMIT`: the limit is the process's and
// outlives the statement (see `sandbox`), and every index connection sets
// it as it opens.
use crate::index::reader::HEAP_LIMIT;

/// The bytes an answer may take as the envelope writes them: the statement,
/// which the envelope repeats, its column names and its rows. Rows times
/// columns times [`Limit::SQLITE_LIMIT_LENGTH`] could pass any memory there
/// is, a name may be as long as the statement and be read 100 times (`*, *,
/// …`), and JSON writes a character in up to six bytes (a control character
/// as `\u0001`, a BLOB as base64, a quote as `\"`). The spill file the
/// envelope may go to is held to it beside the envelope's own fields (the
/// scan, the warnings), and so are the bytes the names and values hold,
/// which are no more than they are written in; each value adds its slot, 32
/// bytes, for 10,000 rows of 100 columns at most. The widest
/// answer of 10,000 rows of the bench trees, every column of `files` and
/// `dirs` joined with `path(id)`, writes 5 MB.
pub const ANSWER_BYTES: usize = 16 << 20;

/// The bytes a value may have. One that `SQLite`'s `printf` pads or repeats to
/// exactly as many is refused on Linux and not on macOS, whose allocator
/// rounds `printf`'s buffer up to hold the NUL behind it.
const VALUE_BYTES: usize = 1_000_000;

/// The bytes a `LIKE` or `GLOB` pattern may have.
const PATTERN_BYTES: usize = 1_000;

/// The bytes a statement may have.
const STATEMENT_BYTES: usize = 100_000;

/// The bytes the wrapper ([`wrap`]) adds to a statement, its limit's digits
/// included: `SQLite`'s limit on a statement's length leaves them room
/// beside [`STATEMENT_BYTES`], which the statement's own bytes are held to
/// before `SQLite` sees it.
const WRAPPER_BYTES: usize = 64;

/// The parameters a statement may name, bound to the entry the verb was
/// asked about and the last id below it. Another would read NULL.
const PARAMETERS: [&str; 2] = [":root_id", ":root_last"];

/// The words `SQLite` starts its message with when a statement passes one of
/// its limits, the sandbox's ([`LIMITS`]) or its own: result columns and
/// `ORDER BY` or `GROUP BY` terms, compound terms, a function's arguments,
/// an expression's depth, subqueries nested (and the tables and subqueries
/// of the copies of common table expressions a statement names, 100 in
/// all), the parser's depth, 64 tables in a join, 200 in a `FROM`. A
/// statement's own text comes only after them, as a function's name does;
/// matched anywhere, a name like `"too many"` would read as a limit.
const LIMIT_WORDS: [&str; 8] = [
    "too many columns ",
    "too many terms in ",
    "too many arguments on function ",
    "Expression tree is too large ",
    "VIEWs and/or subqueries nested too deep",
    "Recursion limit",
    "at most 64 tables in a join",
    "too many FROM clause terms",
];

/// `SQLite`'s words for a `?` numbered outside 1 to its limit of 10 (`?0`,
/// `?11`): its error points at the `?`.
const NUMBER_WORDS: &str = "variable number must be between ";

/// `SQLite`'s words for a statement whose parameters it numbers past its
/// limit of 10: one at a time, a name or a `?` taking the next number at
/// its first sight, a `?7` the number 7. Its error points at the parameter
/// that took the eleventh, which may be one of [`PARAMETERS`] (`?10,
/// :root_id`): the refusal names none, and gives `SQLite`'s words.
const COUNT_WORDS: &str = "too many SQL variables";

/// Virtual-machine steps between looks at the clock.
const PROGRESS_OPS: i32 = 1_000;

/// The tables of the index a statement may read.
pub const TABLES: [&str; 9] = [
    "scan_meta",
    "scan_volumes",
    "dirs",
    "files",
    "hardlinks",
    "clones",
    "shared_members",
    "scan_errors",
    "type_stats",
];

/// The table of [`TABLES`] a statement in an MCP tool call confined to
/// roots may not read: `scan_meta`, whose `options` name the files a scan
/// read excludes from (`exclude_files`, `ignore_files`, `caches_extra`) and
/// whose `root_as_given` is the root as a person typed it, through a link
/// or a relative path, and either may lie outside the roots. What a client
/// needs of it, the result's `scan` block gives.
pub const HIDDEN_IN_A_CALL: &str = "scan_meta";

/// The prefixes of `SQLite`'s own tables and of the table-valued functions
/// it registers when a statement first names them (`json_each`), which no
/// module list shows before then.
const SQLITE_NAMESPACES: [&str; 4] = ["sqlite_", "pragma_", "json_", "jsonb_"];

/// The functions a statement may call: `SQLite`'s core scalars and
/// aggregates (and their other names), its date and time functions, its
/// JSON functions, and duscope's.
pub const FUNCTIONS: &[&str] = &[
    "abs",
    "avg",
    "coalesce",
    "count",
    "format",
    "glob",
    "group_concat",
    "hex",
    "if",
    "ifnull",
    "iif",
    "instr",
    "length",
    "like",
    "lower",
    "ltrim",
    "max",
    "min",
    "nullif",
    "printf",
    "quote",
    "replace",
    "round",
    "rtrim",
    "string_agg",
    "substr",
    "substring",
    "sum",
    "total",
    "trim",
    "typeof",
    "unicode",
    "upper",
    // Dates and times.
    "current_date",
    "current_time",
    "current_timestamp",
    "date",
    "datetime",
    "julianday",
    "strftime",
    "time",
    "timediff",
    "unixepoch",
    // JSON, its operators included; json_each and json_tree are tables.
    "->",
    "->>",
    "json",
    "json_array",
    "json_array_length",
    "json_error_position",
    "json_extract",
    "json_group_array",
    "json_group_object",
    "json_insert",
    "json_object",
    "json_patch",
    "json_pretty",
    "json_quote",
    "json_remove",
    "json_replace",
    "json_set",
    "json_type",
    "json_valid",
    "jsonb",
    "jsonb_array",
    "jsonb_extract",
    "jsonb_group_array",
    "jsonb_group_object",
    "jsonb_insert",
    "jsonb_object",
    "jsonb_patch",
    "jsonb_remove",
    "jsonb_replace",
    "jsonb_set",
    // duscope's.
    "human_size",
    "path",
    "under",
];

/// `SQLite`'s limits for the statement: a value, a statement and its
/// wrapper, its columns, its expressions' depth, its compound terms, its
/// program, a function's arguments, attached databases, a LIKE pattern,
/// parameters, triggers, worker threads. `SQLite` grows the program's room
/// by doubling it, and never past 50,000 instructions: the last room below
/// that is the program's limit, and it depends on the first. That is 1,024
/// bytes of the heap (42 instructions), or a 1,200-byte slot of the
/// connection's lookaside (50) where one is free as the program's first
/// instruction is written, as one is after the parse of a statement of a
/// few dozen terms. With the allocator's rounding, the limit is then 43,008
/// or 25,600 instructions on Linux, and 43,690 or 32,768 on macOS, whose
/// allocator rounds sizes up. So a program is held to between about 25,000
/// and 43,000 instructions, by the statement and the platform, and one of
/// 45,000 never runs; `tests/sql.rs` measures a statement of many terms.
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
const LIMITS: [(Limit, i32); 12] = [
    (Limit::SQLITE_LIMIT_LENGTH, VALUE_BYTES as i32),
    (
        Limit::SQLITE_LIMIT_SQL_LENGTH,
        (STATEMENT_BYTES + WRAPPER_BYTES) as i32,
    ),
    (Limit::SQLITE_LIMIT_COLUMN, 100),
    (Limit::SQLITE_LIMIT_EXPR_DEPTH, 100),
    (Limit::SQLITE_LIMIT_COMPOUND_SELECT, 20),
    (Limit::SQLITE_LIMIT_VDBE_OP, 50_000),
    (Limit::SQLITE_LIMIT_FUNCTION_ARG, 32),
    (Limit::SQLITE_LIMIT_ATTACHED, 0),
    (
        Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH,
        PATTERN_BYTES as i32,
    ),
    (Limit::SQLITE_LIMIT_VARIABLE_NUMBER, 10),
    (Limit::SQLITE_LIMIT_TRIGGER_DEPTH, 1),
    (Limit::SQLITE_LIMIT_WORKER_THREADS, 0),
];

/// What `query --sql` was asked.
#[derive(Debug, Clone)]
pub struct SqlQuery<'a> {
    /// The statement.
    pub sql: &'a str,
    /// `--max-rows`: the rows a statement with a `LIMIT` returns at most.
    pub max_rows: usize,
    /// `--timeout`.
    pub timeout: Duration,
    /// The entry `:root_id` names.
    pub root_id: u32,
}

/// The statements of this process that ran past their deadlines and have
/// not ended.
static STATEMENTS: Statements = Statements::new();

/// Waits, until `until`, for the statements answered at their deadlines and
/// still running: whether none is left. One still holds the memory it took,
/// and the heap limit the sandbox sets is the process's: whatever else used
/// `SQLite` beside it could run out, and read "out of memory" as a damaged
/// index. So `duscope mcp` runs no call's verb until they have ended.
pub fn settled(until: Instant) -> bool {
    STATEMENTS.ended(until)
}

/// The rows `q.sql` returns from `index`, in the sandbox: by `q.timeout`,
/// or a moment after.
pub fn sql(index: &Index, q: &SqlQuery<'_>) -> Result<SqlResult, CoreError> {
    let deadline = Instant::now() + q.timeout;
    let root_last = index.node(q.root_id).last_id;
    let (file, text) = (index.file().to_owned(), q.sql.to_owned());
    // Read here, on the verb's thread, where a tool call's roots are: the
    // statement runs on a thread of its own.
    let hide_meta = crate::live::anything_outside();
    // The sandbox's second reader of the file `index` checked and holds
    // open (`Index::again`), made here: the statement's thread outlives
    // this borrow of `index`.
    let scan = index.again()?;
    let &SqlQuery {
        max_rows,
        timeout,
        root_id,
        ..
    } = q;
    STATEMENTS
        .run(deadline, move || {
            let q = SqlQuery {
                sql: &text,
                max_rows,
                timeout,
                root_id,
            };
            rows(&file, scan, &q, root_last, deadline, hide_meta)
        })
        .map_err(|e| {
            CoreError::SqlDenied(format!("query could not start the statement's thread: {e}"))
        })?
        .unwrap_or_else(|why| Err(timed_out(why, timeout)))
}

/// The error of a statement with no answer by its `timeout`: it ran past
/// it, or never started.
fn timed_out(why: Unanswered, timeout: Duration) -> CoreError {
    let seconds = timeout.as_secs();
    CoreError::SqlTimeout(match why {
        Unanswered::Ran => TimedOut::Ran(seconds),
        Unanswered::Behind => TimedOut::Behind(seconds),
    })
}

/// [`sql`] on the index in `file`, `scan` a second reader of it, stopped
/// at `deadline` where it can be; with `hide_meta`, reading no
/// [`HIDDEN_IN_A_CALL`].
fn rows(
    file: &Path,
    scan: Index,
    q: &SqlQuery<'_>,
    root_last: u32,
    deadline: Instant,
    hide_meta: bool,
) -> Result<SqlResult, CoreError> {
    // Its own bytes, before SQLite sees them with the wrapper's.
    if q.sql.len() > STATEMENT_BYTES {
        return Err(statement_too_long());
    }
    let (body, limited, numbered) = statement(q.sql);
    let limit = limit(limited, q.max_rows);
    let (mut db, reader) = sandbox(file, scan, deadline)?;
    // From here until the statement has ended, the connection is interrupted
    // once the deadline has passed, which it may have as the file opened.
    let running = running(&db);
    if Instant::now() >= deadline {
        return Err(timed_out(Unanswered::Ran, q.timeout));
    }
    // Why the authorizer denied what it denied first: SQLite says only
    // "not authorized".
    let refused: Arc<Mutex<Option<String>>> = Arc::default();
    let seen = Arc::clone(&refused);
    let schema = schema(file, &db)?;
    db.authorizer(Some(move |ctx: AuthContext<'_>| {
        authorize(&ctx, &schema, hide_meta, &seen)
    }))
    .map_err(|e| setup(file, &e))?;
    db.progress_handler(PROGRESS_OPS, Some(move || Instant::now() >= deadline))
        .map_err(|e| setup(file, &e))?;
    let compiling = |e: rusqlite::Error| failure(&e, &refused, q.timeout, Stage::Compile);
    let fail = |e: rusqlite::Error| failure(&e, &refused, q.timeout, Stage::Run);
    // The statement alone first: one, read-only, and with no parameter but
    // the two.
    let empty =
        || CoreError::SqlInvalid("the statement is empty: give query one SELECT".to_owned());
    let alone = one(&db, q.sql).map_err(compiling)?.ok_or_else(empty)?;
    if !alone.readonly() {
        return Err(CoreError::SqlDenied(
            "query runs a statement that reads, and this one writes".to_owned(),
        ));
    }
    // SQLite names a place by the parameter that takes it first, so a `?1`
    // after `:root_id` takes `:root_id`'s place unseen: the text says it is
    // there. It counts where SQLite read a parameter at all, so that a `?`
    // `statement` read where SQLite's tokens hold none (it skips the same
    // quotes and comments) cannot refuse a statement that names none.
    let other = unbound(&alone).or_else(|| numbered.filter(|_| alone.parameter_count() > 0));
    if let Some(name) = other {
        return Err(not_bound(name));
    }
    // The statement's own names: the wrapper's `*` would rename a second
    // `id` to `id:1`.
    let columns: Vec<String> = alone.column_names().map(str::to_owned).collect();
    drop(alone);
    let wrapped = wrap(body, limit);
    let mut stmt = one(&db, &wrapped).map_err(compiling)?.ok_or_else(empty)?;
    for (name, value) in PARAMETERS.into_iter().zip([q.root_id, root_last]) {
        if let Some(at) = stmt.parameter_index(name).map_err(fail)? {
            stmt.raw_bind_parameter(at, value).map_err(fail)?;
        }
    }
    let mut rows: Vec<Vec<SqlValue>> = Vec::new();
    // The answer's bytes as JSON: the statement and the column names,
    // before a row is read; then each value, a comma or bracket after it,
    // and a row's other bracket and comma.
    let mut written = self::written(&q.sql) + self::written(&columns);
    if written > ANSWER_BYTES {
        return Err(too_long());
    }
    let mut truncated = false;
    let mut cursor = stmt.raw_query();
    while let Some(row) = cursor.next().map_err(fail)? {
        if rows.len() == limit {
            truncated = true;
            break;
        }
        let mut values = Vec::with_capacity(columns.len());
        written += 2;
        for at in 0..columns.len() {
            let value = value(row.get_ref(at).map_err(fail)?);
            written += self::written(&value) + 1;
            if written > ANSWER_BYTES {
                return Err(too_long());
            }
            values.push(value);
        }
        rows.push(values);
    }
    drop(cursor);
    drop(running);
    // What `path` and `under` could not read, they answered wrongly: the
    // reader they read through says what failed, and whether a budget cut
    // to the pages the file holds stopped it.
    let (failed, budget_cut) = {
        let index = reader.lock().unwrap_or_else(PoisonError::into_inner);
        (index.failure(), index.budget_cut())
    };
    if let Some(message) = failed {
        return Err(if message.contains("out of memory") {
            memory()
        } else {
            CoreError::IndexCorrupt {
                file: file.display().to_string(),
                message,
                budget_cut,
            }
        });
    }
    Ok(SqlResult {
        columns,
        row_count: rows.len() as u64,
        rows,
        truncated,
        limit: limit as u64,
        limited,
    })
}

/// The one statement `sql` holds, if any; a second is an error. rusqlite's
/// own `prepare` asks the same of the text behind the first statement, and
/// so on, a frame of the stack for each.
fn one<'db>(db: &'db Connection, sql: &str) -> rusqlite::Result<Option<Statement<'db>>> {
    let mut statements = Batch::new(db, sql);
    let first = statements.next()?;
    match statements.next()? {
        Some(_) => Err(rusqlite::Error::MultipleStatement),
        None => Ok(first),
    }
}

/// The rows a statement returns at most under `--max-rows`: `max_rows`
/// when it has a `LIMIT` of its own (`limited`), 25 (or `max_rows`, if
/// lower) when it has not.
fn limit(limited: bool, max_rows: usize) -> usize {
    if limited {
        max_rows
    } else {
        DEFAULT_LIMIT.min(max_rows)
    }
}

/// `body` as the sandbox runs it, returning a row past `limit` if it has
/// one. A line of its own each side, so that a comment at the statement's
/// end ends before the wrapper's parenthesis.
fn wrap(body: &str, limit: usize) -> String {
    format!("SELECT * FROM (\n{body}\n) LIMIT {}", limit + 1)
}

/// The first parameter `stmt` names that is not one of [`PARAMETERS`]: one
/// with a name first (`?7` leaves the places before it without one), then
/// a `?` without.
///
/// A name is a slice of the statement, a `&str`, that `SQLite` cuts at
/// ASCII bytes: UTF-8, as rusqlite's `parameter_name` expects of it.
fn unbound<'s>(stmt: &'s Statement<'_>) -> Option<&'s str> {
    let names: Vec<Option<&str>> = (1..=stmt.parameter_count())
        .map(|at| stmt.parameter_name(at))
        .collect();
    let other = names
        .iter()
        .flatten()
        .find(|name| !PARAMETERS.contains(name));
    other
        .copied()
        .or_else(|| names.contains(&None).then_some("?"))
}

/// The usage error of a statement that names `name`, a parameter `query`
/// does not bind.
fn not_bound(name: &str) -> CoreError {
    CoreError::SqlInvalid(format!(
        "query binds {} and {} only, and {name} is not one of them",
        PARAMETERS[0], PARAMETERS[1]
    ))
}

/// The usage error of a statement whose parameters `SQLite` refused in
/// `message`, its own words, where it points at none `query` could name.
fn not_numbered(message: &str) -> CoreError {
    CoreError::SqlInvalid(format!(
        "{message}: query binds {} and {} only",
        PARAMETERS[0], PARAMETERS[1]
    ))
}

/// The `?` parameter that `rest` starts with, its number's digits with it,
/// as `SQLite` reads it.
fn numbered(rest: &str) -> Option<&str> {
    let digits = rest
        .strip_prefix('?')?
        .bytes()
        .take_while(u8::is_ascii_digit);
    rest.get(..=digits.count())
}

/// The `?` parameter `SQLite`'s error `e` points at, if it points at one.
fn numbered_at(e: &rusqlite::Error) -> Option<&str> {
    match e {
        rusqlite::Error::SqlInputError { sql, offset, .. } => usize::try_from(*offset)
            .ok()
            .and_then(|at| sql.get(at..))
            .and_then(numbered),
        _ => None,
    }
}

/// `sql_denied` for an answer past [`ANSWER_BYTES`].
fn too_long() -> CoreError {
    CoreError::SqlDenied(format!(
        "the statement, its column names and its rows passed the {} MiB they may take as \
         JSON: select fewer rows or columns, or shorter values or names",
        ANSWER_BYTES >> 20
    ))
}

/// `sql_denied` for a statement that outgrew the heap limit.
fn memory() -> CoreError {
    CoreError::SqlDenied(format!(
        "the statement needed more than the {} MiB of memory query allows",
        HEAP_LIMIT >> 20
    ))
}

/// `sql_denied` for a statement past [`STATEMENT_BYTES`].
fn statement_too_long() -> CoreError {
    CoreError::SqlDenied(format!(
        "the statement passed the {STATEMENT_BYTES} bytes query allows"
    ))
}

/// `sql_denied` for a statement `SQLite` ran out of room compiling: its
/// program passed its limit, or the memory did. `SQLite` says "out of
/// memory" for either, and either can come first: a long `IN` list fails at
/// the program's limit with little memory in use, and a common table
/// expression that holds one, named 97 times, fails at the heap limit as
/// `SQLite` copies it, before any instruction is written.
fn program() -> CoreError {
    CoreError::SqlDenied(
        "the statement compiles to a longer program, or takes more memory to compile, than \
         query allows"
            .to_owned(),
    )
}

/// The index the functions read through, shared by them.
type Reader = Arc<Mutex<Index>>;

/// The sandbox's connection to the index in `file`, `scan` a second reader
/// of it, duscope's functions registered and stopping at `deadline`, with
/// neither the authorizer nor the progress handler yet; and the index the
/// functions read through, `scan` itself.
fn sandbox(file: &Path, scan: Index, deadline: Instant) -> Result<(Connection, Reader), CoreError> {
    // The file `scan` checked and holds open, under the open's deadline,
    // its schema, layout and page size checked before any statement here.
    let db = scan.connect_again()?;
    for (setting, on) in [
        (DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true),
        (DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false),
        (DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false),
        (DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false),
        (DbConfig::SQLITE_DBCONFIG_ENABLE_ATTACH_CREATE, false),
        (DbConfig::SQLITE_DBCONFIG_ENABLE_ATTACH_WRITE, false),
    ] {
        db.set_db_config(setting, on).map_err(|e| setup(file, &e))?;
    }
    for (limit, value) in LIMITS {
        db.set_limit(limit, value).map_err(|e| setup(file, &e))?;
    }
    // Before the authorizer, which denies every PRAGMA. The heap limit is
    // the process's: a pragma lowers it and never raises it, and nothing
    // raises it again, so it outlives this statement and holds every later
    // use of SQLite in the process to 256 MiB. Every index connection has
    // set it already as it opened (`harden`), so here it only repeats it:
    // in `duscope mcp`, a long-lived process, it holds every `duscope_scan`
    // save after the first read of a saved scan. A save's own SQLite memory
    // is about 2 MB, its index sort spilling to a file; only if that file
    // fails and the sort moves into memory may a save of several million
    // files run out under the limit. Raising the limit again would need
    // `unsafe`, which this crate forbids. A statement that runs on after its
    // answer holds what it took until it ends ([`settled`]). The temporary
    // store, in memory, was set before the connection's schema was checked
    // (`Index::connect_again`): set after, it could reset the schema.
    db.execute_batch(&format!("PRAGMA hard_heap_limit = {HEAP_LIMIT};"))
        .map_err(|e| setup(file, &e))?;
    // The functions read the index through a connection of their own,
    // without the sandbox's limits: what they read is duscope's to decide.
    let reader: Reader = Arc::new(Mutex::new(scan));
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_DIRECTONLY;
    let paths = Arc::clone(&reader);
    db.create_scalar_function("path", 1, flags, move |ctx| {
        let index = paths.lock().unwrap_or_else(PoisonError::into_inner);
        let clock = &mut Clock::new(deadline);
        Ok(match id_arg(ctx, 0, &index) {
            Some(id) => path(&index, id, clock)?,
            None => None,
        })
    })
    .map_err(|e| setup(file, &e))?;
    let ranges = Arc::clone(&reader);
    db.create_scalar_function("under", 2, flags, move |ctx| {
        let index = ranges.lock().unwrap_or_else(PoisonError::into_inner);
        let (Some(id), Some(root)) = (int_arg(ctx, 0), id_arg(ctx, 1, &index)) else {
            return Ok(None);
        };
        let last = index.node(root).last_id;
        Ok(Some(id >= i64::from(root) && id <= i64::from(last)))
    })
    .map_err(|e| setup(file, &e))?;
    db.create_scalar_function("human_size", 1, flags, |ctx| {
        let bytes = match ctx.get_raw(0) {
            ValueRef::Integer(n) => n,
            // An average or a total: the nearest whole byte.
            ValueRef::Real(x) if x.is_finite() => whole(x),
            _ => return Ok(None),
        };
        let size = human_size(bytes.unsigned_abs());
        Ok(Some(if bytes < 0 { format!("-{size}") } else { size }))
    })
    .map_err(|e| setup(file, &e))?;
    functions::register(&db, deadline).map_err(|e| setup(file, &e))?;
    Ok((db, reader))
}

/// `x` rounded to the nearest integer, saturating past `i64`'s range.
#[allow(clippy::cast_possible_truncation)]
fn whole(x: f64) -> i64 {
    x.round() as i64
}

/// What the index's file holds, and the virtual-table modules a statement
/// could name as tables (`json_each`), read before the authorizer, which
/// denies reads of `sqlite_schema` and every `PRAGMA`.
#[derive(Debug, Default)]
struct Schema {
    /// Every table, index, view and trigger, and every module.
    names: Vec<String>,
    /// The views and triggers: what reads through them is theirs, not the
    /// statement's.
    actors: Vec<String>,
}

fn schema(file: &Path, db: &Connection) -> Result<Schema, CoreError> {
    let mut stmt = db
        .prepare("SELECT name, type IN ('view', 'trigger') FROM sqlite_schema")
        .map_err(|e| setup(file, &e))?;
    let rows: Vec<(String, bool)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .and_then(Iterator::collect)
        .map_err(|e| setup(file, &e))?;
    let mut schema = Schema::default();
    for (name, actor) in rows {
        if actor {
            schema.actors.push(name.clone());
        }
        schema.names.push(name);
    }
    let mut modules = db
        .prepare("SELECT name FROM pragma_module_list")
        .map_err(|e| setup(file, &e))?;
    let modules: Vec<String> = modules
        .query_map([], |row| row.get(0))
        .and_then(Iterator::collect)
        .map_err(|e| setup(file, &e))?;
    schema.names.extend(modules);
    Ok(schema)
}

/// The authorizer: a `SELECT`, reads of the index's tables (not through a
/// view or trigger, nor of an attached or temporary database), with
/// `hide_meta` none of [`HIDDEN_IN_A_CALL`], and the allowed functions.
/// `schema` names what the file holds. What it denies first, it says why in
/// `refused`.
fn authorize(
    ctx: &AuthContext<'_>,
    schema: &Schema,
    hide_meta: bool,
    refused: &Mutex<Option<String>>,
) -> Authorization {
    let why = match ctx.action {
        AuthAction::Select | AuthAction::Recursive => return Authorization::Allow,
        AuthAction::Read { table_name, .. }
            if hide_meta && table_name.eq_ignore_ascii_case(HIDDEN_IN_A_CALL) =>
        {
            format!(
                "query reads no {HIDDEN_IN_A_CALL} in an MCP tool call: its options and \
                 root_as_given may name files and places outside the server's roots"
            )
        }
        AuthAction::Read {
            table_name,
            column_name,
        } => {
            // A common table expression is the accessor of what it reads,
            // as a view or trigger is.
            let direct = ctx
                .accessor
                .is_none_or(|by| !schema.actors.iter().any(|a| a.eq_ignore_ascii_case(by)));
            let allowed = if column_name.is_empty() {
                // A table the statement reads none of the columns of
                // (`count(*)`), by the name it gives: one of the index's,
                // or a name neither the file nor a module holds anything
                // under (a common table expression's). It reads no values
                // either way.
                let named = |name: &str| name.eq_ignore_ascii_case(table_name);
                direct
                    && ctx
                        .database_name
                        .is_none_or(|db| db.eq_ignore_ascii_case("main"))
                    && (TABLES.iter().any(|t| named(t))
                        || !(SQLITE_NAMESPACES.iter().any(|prefix| {
                            table_name
                                .get(..prefix.len())
                                .is_some_and(|p| p.eq_ignore_ascii_case(prefix))
                        }) || schema.names.iter().any(|s| named(s))))
            } else {
                direct && ctx.database_name == Some("main") && TABLES.contains(&table_name)
            };
            if allowed {
                return Authorization::Allow;
            }
            format!("query reads the index's tables only, and {table_name} is not one of them")
        }
        AuthAction::Function { function_name } => {
            if FUNCTIONS
                .iter()
                .any(|f| f.eq_ignore_ascii_case(function_name))
            {
                return Authorization::Allow;
            }
            format!("{function_name} is not one of the functions query allows")
        }
        AuthAction::Pragma { pragma_name, .. } => {
            format!("PRAGMA {pragma_name} is not allowed: query runs a SELECT and nothing else")
        }
        AuthAction::Attach { .. } | AuthAction::Detach { .. } => {
            "ATTACH is not allowed: query reads the one saved scan".to_owned()
        }
        AuthAction::Insert { .. } | AuthAction::Update { .. } | AuthAction::Delete { .. } => {
            "query runs a statement that reads, and this one writes".to_owned()
        }
        _ => "query runs a SELECT and nothing else".to_owned(),
    };
    refused
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get_or_insert(why);
    Authorization::Deny
}

/// The statement before its first `;`, whether it has a `LIMIT` of its
/// own: one outside parentheses, quotes and comments, and the first `?`
/// parameter outside quotes and comments, with its number or without.
/// `SQLite` has prepared the whole by now, so only a statement it reads as
/// one comes here: past its first `;` are only comments.
fn statement(sql: &str) -> (&str, bool, Option<&str>) {
    let bytes = sql.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$' || b >= 0x80;
    let mut depth = 0i32;
    let mut limited = false;
    let mut question = None;
    let mut at = 0;
    while at < bytes.len() {
        let rest = &bytes[at..];
        match bytes[at] {
            b'-' if rest.starts_with(b"--") => {
                at += rest.iter().position(|&b| b == b'\n').unwrap_or(rest.len());
            }
            b'/' if rest.starts_with(b"/*") => {
                match rest[2..].windows(2).position(|w| w == b"*/") {
                    Some(end) => at += end + 4,
                    // A comment `SQLite` ends at the end of the input
                    // would swallow the wrapper's parenthesis: the
                    // statement ends where it starts.
                    None => return (&sql[..at], limited, question),
                }
            }
            quote @ (b'\'' | b'"' | b'`' | b'[') => {
                let close = if quote == b'[' { b']' } else { quote };
                at += 1;
                while at < bytes.len() {
                    if bytes[at] == close {
                        // A doubled quote is one inside the quotes.
                        if close != b']' && bytes.get(at + 1) == Some(&close) {
                            at += 2;
                            continue;
                        }
                        break;
                    }
                    at += 1;
                }
                at += 1;
            }
            b'(' => {
                depth += 1;
                at += 1;
            }
            b')' => {
                depth -= 1;
                at += 1;
            }
            b';' => return (&sql[..at], limited, question),
            // A parameter's name is not a keyword.
            b':' | b'@' | b'$' | b'?' => {
                if question.is_none() {
                    question = sql.get(at..).and_then(numbered);
                }
                at += 1;
                while at < bytes.len() && word(bytes[at]) {
                    at += 1;
                }
            }
            b if word(b) => {
                let start = at;
                while at < bytes.len() && word(bytes[at]) {
                    at += 1;
                }
                if depth == 0 && bytes[start..at].eq_ignore_ascii_case(b"limit") {
                    limited = true;
                }
            }
            _ => at += 1,
        }
    }
    (sql, limited, question)
}

/// A value of a row, as the envelope writes it.
fn value(value: ValueRef<'_>) -> SqlValue {
    match value {
        ValueRef::Null => SqlValue::Null,
        ValueRef::Integer(n) => SqlValue::Integer(n),
        ValueRef::Real(x) => SqlValue::Real(x),
        ValueRef::Text(text) => match std::str::from_utf8(text) {
            Ok(text) => SqlValue::Text(text.to_owned()),
            Err(_) => SqlValue::Bytes(text.to_vec()),
        },
        ValueRef::Blob(bytes) => SqlValue::Bytes(bytes.to_vec()),
    }
}

/// The bytes `value` takes as the envelope writes it ([`json`](crate::envelope::json)),
/// counted as it is written and never held.
pub(crate) fn written(value: &impl serde::Serialize) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Nothing fails: the count takes every byte, and every value can be
    // written.
    let _ = crate::envelope::json::to_writer(&mut count, value);
    count.0
}

/// The integer argument `at`; `None` for a NULL or another type.
fn int_arg(ctx: &Context<'_>, at: usize) -> Option<i64> {
    match ctx.get_raw(at) {
        ValueRef::Integer(n) => Some(n),
        _ => None,
    }
}

/// The argument `at` as an id of `index`; `None` for one it does not have.
fn id_arg(ctx: &Context<'_>, at: usize, index: &Index) -> Option<u32> {
    int_arg(ctx, at)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&id| id < index.len())
}

/// `path(id)`: text where the path is UTF-8, a BLOB where it is not.
/// `None` where the parents do not reach the root within the scan's
/// entries, as in a damaged index.
fn path(index: &Index, id: u32, clock: &mut Clock) -> Result<Option<Value>, Late> {
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut at = id;
    for _ in 0..index.len() {
        if at == 0 {
            let mut path = index.root_path().as_os_str().as_bytes().to_vec();
            for name in names.iter().rev() {
                if path.last() != Some(&b'/') {
                    path.push(b'/');
                }
                path.extend_from_slice(name);
            }
            return Ok(Some(match String::from_utf8(path) {
                Ok(text) => Value::Text(text),
                Err(e) => Value::Blob(e.into_bytes()),
            }));
        }
        clock.spend(1)?;
        names.push(index.name(at).into_owned());
        at = index.node(at).parent;
    }
    Ok(None)
}

/// `bytes` in IEC units with one decimal, as tables and footers show them
/// (`412.3 GiB`; `999 B` below a KiB). A value that rounds up to the next
/// unit is shown in it (`1.0 MiB`, not `1024.0 KiB`).
pub fn human_size(bytes: u64) -> String {
    scaled(
        bytes,
        1024,
        &["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"],
    )
}

/// A failure setting the sandbox up on `file`: it is not one `SQLite` opens
/// as the reader did.
fn setup(file: &Path, e: &rusqlite::Error) -> CoreError {
    CoreError::IndexCorrupt {
        file: file.display().to_string(),
        message: e.to_string(),
        budget_cut: false,
    }
}

/// Where a statement failed: as `SQLite` compiled it, or as it ran.
#[derive(Debug, Clone, Copy)]
enum Stage {
    Compile,
    Run,
}

/// The error a statement's failure is, `stage` where it failed:
/// `sql_denied` for what the sandbox refused (the authorizer, a limit of
/// its own or of `SQLite`'s, the memory, a function it does not have, a
/// second statement), each limit named; `sql_timeout` past the deadline;
/// and a usage error for what `SQLite` cannot prepare, and for parameters
/// `query` does not bind.
fn failure(
    e: &rusqlite::Error,
    refused: &Mutex<Option<String>>,
    timeout: Duration,
    stage: Stage,
) -> CoreError {
    let (code, message) = match e {
        rusqlite::Error::SqliteFailure(error, message) => (Some(error.code), message.clone()),
        rusqlite::Error::SqlInputError { error, msg, .. } => (Some(error.code), Some(msg.clone())),
        rusqlite::Error::MultipleStatement => {
            return CoreError::SqlDenied(
                "query runs one statement, and this is more than one".to_owned(),
            );
        }
        _ => (None, None),
    };
    let message = message.unwrap_or_else(|| e.to_string());
    // Whatever failed once the authorizer denied something failed for it,
    // whichever code SQLite gives (a function it denies is SQLITE_ERROR).
    if let Some(why) = refused
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
    {
        return CoreError::SqlDenied(why);
    }
    let starts = |words: &[&str]| words.iter().any(|w| message.starts_with(w));
    match code {
        Some(ErrorCode::AuthorizationForStatementDenied) => CoreError::SqlDenied(message),
        Some(ErrorCode::OperationInterrupted) => timed_out(Unanswered::Ran, timeout),
        // The program's limit is SQLite's "out of memory" too.
        Some(ErrorCode::OutOfMemory) => match stage {
            Stage::Compile => program(),
            Stage::Run => memory(),
        },
        // SQLite's own check of the length, which the statement's bytes,
        // checked first, and the wrapper's room leave unreached.
        Some(ErrorCode::TooBig) if message == "statement too long" => statement_too_long(),
        // A value a function makes, or a row SQLite writes as a record to
        // sort or store it (ORDER BY, GROUP BY, DISTINCT, UNION, a
        // materialized table), with the sort key it sorts by, which may
        // repeat a column: SQLite says "string or blob too big" for both.
        Some(ErrorCode::TooBig) => CoreError::SqlDenied(format!(
            "a value, or a row that SQLite sorts or stores, its sort key counted, passed the \
             {VALUE_BYTES} bytes query allows"
        )),
        // `like` and `glob` are duscope's, and say it in SQLite's words.
        _ if message == "LIKE or GLOB pattern too complex" => CoreError::SqlDenied(format!(
            "a LIKE or GLOB pattern passed the {PATTERN_BYTES} bytes query allows"
        )),
        _ if message.starts_with(NUMBER_WORDS) => {
            numbered_at(e).map_or_else(|| not_numbered(&message), not_bound)
        }
        _ if message.starts_with(COUNT_WORDS) => not_numbered(&message),
        _ if message.starts_with("no such function") => CoreError::SqlDenied(format!(
            "{message}: query allows SQLite's core, date and JSON functions and duscope's"
        )),
        _ if starts(&LIMIT_WORDS) => CoreError::SqlDenied(message),
        _ => CoreError::SqlInvalid(message),
    }
}

#[cfg(test)]
mod tests;
