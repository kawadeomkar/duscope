//! The list verbs: `top`, `tree`, `by-type`, `stale`, `caches`, and the
//! rows `scan` prints. Each turns its flags into a query of
//! `duscope_core::query`, runs it on its source (a saved scan, or a scan
//! run for it), and writes the envelope.

use std::ffi::OsStr;
use std::path::Path;

use duscope_core::CoreError;
use duscope_core::config::{CHECKED_CAP, CHECKED_GLOB_TEXT, CHECKED_GLOBS};
use duscope_core::envelope::{
    ByTypeEntry, CacheEntry, Envelope, ProjectEntry, QueryBlock, SCHEMA_VERSION, StaleEntry, Tool,
    TopEntry, TreeEntry, Warning,
};
use duscope_core::index::ScanId;
use duscope_core::query::{
    self, After, ByTypeQuery, ByTypeRows, CacheRows, CachesQuery, Cursor, DEFAULT_MIN_SIZE,
    Filters, Page, ProjectRows, Regex, SizeKind, StaleQuery, StaleRows, TimeField, TopQuery,
    TopRows, TreeQuery, TreeRows, TreeView, query_hash, timegrammar,
};
use duscope_core::rules::Classes;
use duscope_walk::{AtimeUpdates, VolumeInfo};

use super::next::{self, Hinted};
use super::scan;
use super::source::{self, Source, attrs_of_named, core_failure};
use super::{Exit, Failure};
use crate::cli::{
    AttrsArg, ByTypeArgs, CachesArgs, Configured, IndexArgs, KindArg, QueryArgs, ScanArgs, SortKey,
    StaleArgs, TimeField as TimeArg, TopArgs, TreeArgs, WalkArgs,
};
use crate::out::{Format, Output, Row};

/// `--limit`'s default, and its cap unless `-o FILE` or `--format ndjson`
/// takes the rows.
const DEFAULT_LIMIT: usize = 25;
const MAX_LIMIT: usize = 100;

/// `stale`'s window without `--older-than`.
const DEFAULT_STALE_AGE: &str = "180d";

/// What every list verb settles before it runs its query.
struct Prepared {
    source: Source,
    size: SizeKind,
    now: i64,
    filters: Filters,
    limit: Option<usize>,
    sort: query::SortKey,
    reverse: bool,
    /// Warnings the flags themselves raise (`tz_unavailable`).
    warnings: Vec<Warning>,
}

/// `--cursor`, decoded: the cursor, and the instant its first page read
/// as now, which a cursor of an earlier duscope does not carry.
pub(super) struct Given {
    cursor: Cursor,
    now: Option<i64>,
}

/// The shared flags a verb reads itself, not as filters.
#[derive(Debug, Clone, Copy, Default)]
struct Owns {
    /// `--min-size` (`stale`, `caches`).
    min_size: bool,
    /// `--older-than` (`stale`).
    older_than: bool,
}

/// The rows of `scan`: the root's largest entries, as `top` lists them by
/// default; on a terminal, or with `--treemap always`, the treemap. With
/// `--save`, the scan is saved in `save_in`, the index directory; `--reuse`
/// looks in `index_dir`, which may be none.
pub fn scan(
    args: &ScanArgs,
    index_dir: Option<&Path>,
    save_in: Option<&Path>,
    output: &Output,
) -> Result<(), Failure> {
    if output.format != Format::Treemap && output.fields_first::<TopEntry>("scan")? {
        return Ok(());
    }
    // The map's flags are settled first: a refused one costs no scan.
    let style = if output.format == Format::Treemap {
        Some(super::treemap::style(args, output)?)
    } else {
        None
    };
    // The files of patterns, read once whether a saved scan's check or the
    // scan reads them first.
    let files = scan::PatternFiles::default();
    if let Some(age) = &args.reuse {
        if style.is_some() {
            return Err(Failure::new(
                Exit::Usage,
                "usage",
                "--reuse prints a saved scan's rows, and the treemap is drawn only from a scan run now",
            )
            .hint("Run duscope scan --reuse with --treemap never, --plain or --json, or draw the saved scan with duscope view"));
        }
        if let Some(saved) =
            source::reusable_reading(&args.walk, &args.exclude, age, index_dir, &files)?
        {
            // Handed to a tool call again: the server keeps it as one of the
            // scans it handed out last, not by when it was saved.
            if super::mcp::running_call().is_some()
                && let (Source::Saved { index, .. }, Some(dir)) = (&saved, index_dir)
            {
                super::scans::renew_served(dir, index.meta().scan_id.as_str());
            }
            return reused(saved, args, output);
        }
    }
    let scanned = scan::scan_reading(&args.walk, &args.exclude, &files)?;
    // The id is chosen before anything is written, so the output can carry
    // it; the index is written only after the output is out.
    let id = save_in
        .map(|dir| scan::scan_id(&scanned, dir).map(|id| (id, dir)))
        .transpose()?;
    // The hints that take the scan again name the scan saved.
    let file = id
        .as_ref()
        .map(|(id, dir)| (id.as_str(), duscope_core::index::index_path(dir, id)));
    let saved = file.as_ref().map(|(id, file)| (*id, file.as_path()));
    let scanned = if let Some(style) = &style {
        super::treemap::draw(&scanned, args, output, style, saved)?;
        scanned
    } else {
        // scan saves its own scan below, with its excludes and its line.
        let fresh = Source::Fresh {
            scanned: Box::new(scanned),
            save: None,
            not_saved: None,
        };
        let (mut envelope, footer, fresh) =
            top_envelope(fresh, &args.walk, None, "scan", false, true, None, output)?;
        if let Some((id, dir)) = &id {
            source::saved_as(&mut envelope, &fresh, id, dir);
        }
        envelope.next = next::list(&envelope, saved.map(|(_, file)| file));
        output.list(&envelope, &footer)?;
        match fresh {
            Source::Fresh { scanned, .. } => *scanned,
            Source::Saved { .. } => return Ok(()),
        }
    };
    match &id {
        Some((id, dir)) => scan::save(&scanned, &args.walk, &args.exclude, id, dir, output, true),
        None => Ok(()),
    }
}

/// `scan --reuse`, when a saved scan answers: its rows, as a scan of the
/// tree would print them, and nothing saved. They are read and written as
/// `top`'s are ([`write_ranked`]), so a failed read of the saved scan ends
/// them there and fails `index_corrupt`.
fn reused(saved: Source, args: &ScanArgs, output: &Output) -> Result<(), Failure> {
    if let Some(id) = saved.scan_id() {
        log::info!("printing the saved scan {id} in place of a scan");
    }
    let asked = top_asked(saved, &args.walk, None, "scan", false, true, None, output)?;
    let rows = query::top_rows(&*asked.prepared.source.view(), &asked.q);
    write_ranked(
        asked.prepared,
        &args.walk,
        "scan",
        asked.listed,
        &rows,
        Vec::new(),
        None,
        output,
        output.streams(),
    )?;
    Ok(())
}

/// `top`.
pub fn top(args: &TopArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    top_written(args, index_dir, output, output.streams())
        .map_err(|e| attrs_of_named(e, &args.walk, &args.index, args.cursor.is_some()))
}

/// `top`, its rows streamed when `stream` ([`write_ranked`]).
fn top_written(
    args: &TopArgs,
    index_dir: Option<&Path>,
    output: &Output,
    stream: bool,
) -> Result<(), Failure> {
    if output.fields_first::<TopEntry>("top")? {
        return Ok(());
    }
    query_limit(Some(&args.query), output)?;
    let rows = if args.files {
        RowKinds::TopFiles
    } else {
        RowKinds::TopDirs
    };
    kinds_listed(&args.query, rows)?;
    let (cursor, index) = cursor_of(args.cursor.as_deref(), &args.index)?;
    let source = source::source(&args.walk, &index, index_dir)?;
    let asked = top_asked(
        source,
        &args.walk,
        Some((&args.query, args.depth)),
        "top",
        args.files,
        !args.no_cut_through,
        cursor.as_ref(),
        output,
    )?;
    let rows = query::top_rows(&*asked.prepared.source.view(), &asked.q);
    check_seen(asked.q.after.as_ref(), rows.total_count)?;
    write_ranked(
        asked.prepared,
        &args.walk,
        "top",
        asked.listed,
        &rows,
        Vec::new(),
        asked.hash.as_deref(),
        output,
        stream,
    )
}

/// What `top` (or `scan`) asks of a source: the preparation, the query,
/// the depth the rows are listed at, and the hash a cursor carries.
struct TopAsked {
    prepared: Prepared,
    q: TopQuery,
    listed: Option<u32>,
    hash: Option<String>,
}

/// The envelope and footer of `top` (or `scan`, whose `query` is `None`:
/// the defaults, and no pages) on a source, from `cursor`'s page, and the
/// source back for saving. `query` is `top`'s flags and its `--depth`.
// The verb's switches, each a flag of its own.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
pub(super) fn top_envelope(
    source: Source,
    walk: &WalkArgs,
    query: Option<(&QueryArgs, Option<u32>)>,
    verb: &'static str,
    files: bool,
    cut_through: bool,
    cursor: Option<&Given>,
    output: &Output,
) -> Result<(Envelope<TopEntry>, String, Source), Failure> {
    let asked = top_asked(
        source,
        walk,
        query,
        verb,
        files,
        cut_through,
        cursor,
        output,
    )?;
    let page = query::top(&*asked.prepared.source.view(), &asked.q);
    check_seen(asked.q.after.as_ref(), page.total_count)?;
    let (envelope, footer, source) = envelope(
        asked.prepared,
        walk,
        verb,
        asked.listed,
        page,
        Vec::new(),
        asked.hash.as_deref(),
        output,
    );
    let footer = shown(footer, &envelope);
    Ok((envelope, footer, source))
}

/// [`TopAsked`] of `top` (or `scan`) on a source, from `cursor`'s page.
/// `query` is `top`'s flags and its `--depth`.
// The verb's switches, each a flag of its own.
#[allow(clippy::too_many_arguments, clippy::fn_params_excessive_bools)]
fn top_asked(
    source: Source,
    walk: &WalkArgs,
    query: Option<(&QueryArgs, Option<u32>)>,
    verb: &'static str,
    files: bool,
    cut_through: bool,
    cursor: Option<&Given>,
    output: &Output,
) -> Result<TopAsked, Failure> {
    let (depth, query) = (query.and_then(|(_, depth)| depth), query.map(|(q, _)| q));
    let mut prepared = prepare_at(
        source,
        walk,
        query,
        output,
        None,
        Owns::default(),
        cursor.and_then(|given| given.now),
    )?;
    listed_atime(&mut prepared);
    // The depth the rows were listed at, counted from 1 (the flag takes
    // no 0): directories at 1 by default, files at every depth.
    let listed = if files {
        depth
    } else {
        Some(depth.unwrap_or(1))
    };
    let shape = [
        if files { "files" } else { "dirs" },
        if cut_through {
            "cut-through"
        } else {
            "no-cut-through"
        },
    ];
    let hash = query.map(|_| page_hash(&prepared, verb, listed, &shape));
    let after = match (cursor, &hash) {
        (Some(cursor), Some(hash)) => Some(check_cursor(cursor, &prepared, hash)?),
        _ => None,
    };
    let q = TopQuery {
        depth,
        cut_through,
        files,
        filters: prepared.filters.clone(),
        sort: prepared.sort,
        reverse: prepared.reverse,
        limit: prepared.limit,
        size: prepared.size,
        after,
    };
    Ok(TopAsked {
        prepared,
        q,
        listed,
        hash,
    })
}

/// A verb's rows, ranked, and built one at a time.
trait Ranked {
    /// The row a list writes.
    type Row: Row + Hinted;
    /// How many rows there are.
    fn len(&self) -> usize;
    /// The row at `at`, counted from 0.
    fn row(&self, view: &dyn TreeView, at: usize) -> Self::Row;
    /// The page with no row built: its count, cursor and truncation.
    fn head(&self) -> Page<Self::Row>;
}

/// A page of no rows, saying `total_count`, `next` and `truncated`.
fn head<T>(total_count: u64, next: Option<After>, truncated: bool) -> Page<T> {
    Page {
        entries: Vec::new(),
        total_count,
        next,
        truncated,
    }
}

impl Ranked for TopRows {
    type Row = TopEntry;

    fn len(&self) -> usize {
        self.ids.len()
    }

    fn row(&self, view: &dyn TreeView, at: usize) -> TopEntry {
        TopRows::row(self, view, self.ids[at])
    }

    fn head(&self) -> Page<TopEntry> {
        head(self.total_count, self.next, self.truncated)
    }
}

impl Ranked for StaleRows {
    type Row = StaleEntry;

    fn len(&self) -> usize {
        self.ids.len()
    }

    fn row(&self, view: &dyn TreeView, at: usize) -> StaleEntry {
        StaleRows::row(self, view, self.ids[at])
    }

    fn head(&self) -> Page<StaleEntry> {
        head(self.total_count, self.next, self.truncated)
    }
}

impl Ranked for TreeRows {
    type Row = TreeEntry;

    fn len(&self) -> usize {
        TreeRows::len(self)
    }

    fn row(&self, view: &dyn TreeView, at: usize) -> TreeEntry {
        TreeRows::row(self, view, at)
    }

    fn head(&self) -> Page<TreeEntry> {
        head(self.total_count, None, self.truncated)
    }
}

impl Ranked for ByTypeRows {
    type Row = ByTypeEntry;

    fn len(&self) -> usize {
        ByTypeRows::len(self)
    }

    fn row(&self, view: &dyn TreeView, at: usize) -> ByTypeEntry {
        ByTypeRows::row(self, view, at)
    }

    fn head(&self) -> Page<ByTypeEntry> {
        head(self.total_count, None, self.truncated)
    }
}

impl Ranked for CacheRows {
    type Row = CacheEntry;

    fn len(&self) -> usize {
        CacheRows::len(self)
    }

    fn row(&self, view: &dyn TreeView, at: usize) -> CacheEntry {
        CacheRows::row(self, view, at)
    }

    fn head(&self) -> Page<CacheEntry> {
        head(self.total_count, self.next, self.truncated)
    }
}

/// A project's row reads nothing more of the scan.
impl Ranked for ProjectRows {
    type Row = ProjectEntry;

    fn len(&self) -> usize {
        ProjectRows::len(self)
    }

    fn row(&self, _view: &dyn TreeView, at: usize) -> ProjectEntry {
        ProjectRows::row(self, at)
    }

    fn head(&self) -> Page<ProjectEntry> {
        head(self.total_count, None, self.truncated)
    }
}

/// Writes a verb's ranked `rows`. With `stream`,
/// in a format that [`Output::streams`], each row is built as it is written
/// and none is held: the saved scan is checked before the first row, and
/// each row once built ([`Source::failed`]). A row built from a failed read
/// is empty, as is every row after it, so the rows end before it, and the
/// failure is returned (`ndjson` has no trailer). Otherwise every row is
/// built first, as the envelope's entries (which the hints read), and the
/// scan checked before they are written.
// The parts of an envelope, each from where the verb has it.
#[allow(clippy::too_many_arguments)]
fn write_ranked<R: Ranked>(
    prepared: Prepared,
    walk: &WalkArgs,
    verb: &'static str,
    depth: Option<u32>,
    rows: &R,
    extra: Vec<Warning>,
    hash: Option<&str>,
    output: &Output,
    stream: bool,
) -> Result<(), Failure> {
    let mut page = rows.head();
    if !(stream && output.streams()) {
        let view = prepared.source.view();
        page.entries = (0..rows.len()).map(|at| rows.row(&*view, at)).collect();
        drop(view);
        let (envelope, footer, source) =
            envelope(prepared, walk, verb, depth, page, extra, hash, output);
        let footer = shown(footer, &envelope);
        source.check()?;
        return output.list(&envelope, &footer);
    }
    let (mut envelope, footer, source) =
        envelope(prepared, walk, verb, depth, page, extra, hash, output);
    envelope.returned_count = rows.len() as u64;
    let footer = shown(footer, &envelope);
    source.check()?;
    let view = source.view();
    let built = (0..rows.len())
        .map(|at| rows.row(&*view, at))
        .take_while(|_| !source.failed());
    output.list_rows(&envelope, built, || source.check(), &footer)
}

/// `tree`.
pub fn tree(args: &TreeArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    tree_written(args, index_dir, output, output.streams())
        .map_err(|e| attrs_of_named(e, &args.walk, &args.index, false))
}

/// `tree`, its rows streamed when `stream` ([`write_ranked`]).
fn tree_written(
    args: &TreeArgs,
    index_dir: Option<&Path>,
    output: &Output,
    stream: bool,
) -> Result<(), Failure> {
    if output.fields_first::<TreeEntry>("tree")? {
        return Ok(());
    }
    query_limit(Some(&args.query), output)?;
    let source = source::source(&args.walk, &args.index, index_dir)?;
    let mut prepared = prepare(
        source,
        &args.walk,
        Some(&args.query),
        output,
        None,
        Owns::default(),
    )?;
    listed_atime(&mut prepared);
    let q = TreeQuery {
        depth: args.depth,
        min_pct: args.min_pct.unwrap_or(0.0),
        filters: prepared.filters.clone(),
        sort: prepared.sort,
        reverse: prepared.reverse,
        limit: prepared.limit,
        size: prepared.size,
    };
    let rows = query::tree_rows(&*prepared.source.view(), &q);
    let depth = Some(args.depth.unwrap_or(2));
    write_ranked(
        prepared,
        &args.walk,
        "tree",
        depth,
        &rows,
        Vec::new(),
        None,
        output,
        stream,
    )
}

/// The file classes: the vendored ones, with the table `file` names (from
/// `label`, a flag or a configuration key, which the configuration holds on
/// `at`, `file:line`) merged over them.
pub fn classes(file: Option<&Path>, label: &str, at: Option<&str>) -> Result<Classes, Failure> {
    let Some(file) = file else {
        return Ok(Classes::vendored());
    };
    let configured = label.starts_with('[');
    let what = if configured {
        format!("the file the configuration's {label} names")
    } else {
        format!("the file {label} names")
    };
    // The configuration's to fix, named by its place in the file, as every
    // error in the configuration is.
    let placed = |failure: Failure| {
        let failure = if configured {
            failure.of_configuration(at)
        } else {
            failure
        };
        super::mcp::unquoted(failure, &what)
    };
    let refused = |message: String| {
        let failure = Failure::new(Exit::Usage, "usage", message);
        if configured {
            placed(failure.hint(crate::cli::CONFIG_HINT))
        } else {
            placed(failure)
        }
    };
    let named = if configured {
        super::Named::Configuration
    } else {
        super::Named::Flag(label)
    };
    let unread = |e: std::io::Error| {
        let message = format!("{label} {}: {e}", file.display());
        placed(super::named_file_failure(named, file, message, &e))
    };
    // In an MCP tool call through descriptors, a regular file of at most
    // CHECKED_CAP bytes, where the configuration led (Config::load); from a
    // shell by path.
    let text = if duscope_core::live::is_checked() {
        duscope_core::live::read_regular(file, CHECKED_CAP, true).and_then(|bytes| {
            String::from_utf8(bytes).map_err(|_| {
                // What read_to_string says.
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "stream did not contain valid UTF-8",
                )
            })
        })
    } else {
        std::fs::read_to_string(file)
    }
    .map_err(unread)?;
    let user = Classes::parse(&text, &file.display().to_string())
        .map_err(|e| refused(format!("{label} {e}")))?;
    Ok(Classes::vendored().merged(user))
}

/// `by-type`.
pub fn by_type(
    args: &ByTypeArgs,
    index_dir: Option<&Path>,
    output: &Output,
) -> Result<(), Failure> {
    by_type_written(args, index_dir, output, output.streams())
        .map_err(|e| attrs_of_named(e, &args.walk, &args.index, false))
}

/// `by-type`, its rows streamed when `stream` ([`write_ranked`]).
fn by_type_written(
    args: &ByTypeArgs,
    index_dir: Option<&Path>,
    output: &Output,
    stream: bool,
) -> Result<(), Failure> {
    // --classes, else the configuration's [classes] extra.
    let (label, at) = if args.classes == args.walk.classes_extra {
        ("[classes] extra", args.walk.classes_extra_at.as_deref())
    } else {
        ("--classes", None)
    };
    let classes = classes(args.classes.as_deref(), label, at)?;
    if output.fields_first::<ByTypeEntry>("by-type")? {
        return Ok(());
    }
    query_limit(Some(&args.query), output)?;
    kinds_listed(&args.query, RowKinds::ByType)?;
    // Its rows are classes, which have no path to sort by.
    if args.query.sort == Some(SortKey::Path) {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            "--sort path sorts rows by their paths, and by-type's rows are classes, which have none",
        )
        .hint("Rerun duscope by-type with --sort size, count or mtime"));
    }
    let source = source::source(&args.walk, &args.index, index_dir)?;
    let prepared = prepare(
        source,
        &args.walk,
        Some(&args.query),
        output,
        args.max_depth,
        Owns::default(),
    )?;
    let q = ByTypeQuery {
        classes: &classes,
        examples: args.examples.unwrap_or(3),
        filters: prepared.filters.clone(),
        limit: prepared.limit,
        size: prepared.size,
        sort: prepared.sort,
        reverse: prepared.reverse,
    };
    let rows = query::by_type_rows(&*prepared.source.view(), &q);
    write_ranked(
        prepared,
        &args.walk,
        "by-type",
        None,
        &rows,
        Vec::new(),
        None,
        output,
        stream,
    )
}

/// `stale`.
pub fn stale(args: &StaleArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    stale_written(args, index_dir, output, output.streams())
        .map_err(|e| attrs_of_named(e, &args.walk, &args.index, args.cursor.is_some()))
}

/// `stale`, its rows streamed when `stream` ([`write_ranked`]).
fn stale_written(
    args: &StaleArgs,
    index_dir: Option<&Path>,
    output: &Output,
    stream: bool,
) -> Result<(), Failure> {
    if output.fields_first::<StaleEntry>("stale")? {
        return Ok(());
    }
    let older = args
        .query
        .older_than
        .as_deref()
        .unwrap_or(DEFAULT_STALE_AGE);
    let older_than = timegrammar::parse_age(older)
        .map_err(|e| Failure::new(Exit::Usage, "usage", format!("--older-than {e}")))?;
    query_limit(Some(&args.query), output)?;
    kinds_listed(&args.query, RowKinds::Stale)?;
    // --atime implies --attrs full (`cli::apply_config`), so basic was typed.
    if args.atime && args.walk.attrs == AttrsArg::Basic {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            "--atime reads the access times --attrs basic leaves out, so the two do not go together",
        )
        .hint("Run duscope stale --atime without --attrs basic"));
    }
    let (cursor, index) = cursor_of(args.cursor.as_deref(), &args.index)?;
    let source = source::source(&args.walk, &index, index_dir)?;
    let mut prepared = prepare_at(
        source,
        &args.walk,
        Some(&args.query),
        output,
        args.max_depth,
        Owns {
            min_size: true,
            older_than: true,
        },
        cursor.as_ref().and_then(|given| given.now),
    )?;
    let min_size = args.query.min_size.unwrap_or(DEFAULT_MIN_SIZE);
    let given = &mut prepared.filters.given;
    given.insert(0, format!("--older-than={older}"));
    given.insert(1, format!("--min-size={min_size}"));
    if args.atime {
        given.push("--atime".to_owned());
    }
    let hash = page_hash(&prepared, "stale", None, &[]);
    let after = cursor
        .as_ref()
        .map(|cursor| check_cursor(cursor, &prepared, &hash))
        .transpose()?;
    let q = StaleQuery {
        now: prepared.now,
        older_than,
        atime: args.atime,
        first_read: prepared.source.first_read(),
        min_size,
        filters: prepared.filters.clone(),
        sort: prepared.sort,
        reverse: prepared.reverse,
        limit: prepared.limit,
        size: prepared.size,
        after,
    };
    let rows = query::stale_rows(&*prepared.source.view(), &q).map_err(core_failure)?;
    check_seen(q.after.as_ref(), rows.total_count)?;
    let mut warnings = Vec::new();
    warnings.extend(
        scan_age(
            prepared.now,
            prepared.source.finished_ns(),
            older_than,
            older,
        )
        .map(|age| Warning {
            hint: scan_age_hint(&prepared.source),
            ..age
        }),
    );
    if args.atime {
        warnings.extend(prepared.source.atime_unreliable(older_than, Judged::Stale));
    }
    if let Source::Saved { index, .. } = &prepared.source
        && !index.holds_ctimes()
    {
        warnings.push(Warning {
            code: "attrs_not_collected",
            message: format!(
                "saved scan {} is an import ({}), which holds no change times: stale judged the \
                 modification times alone",
                index.meta().scan_id,
                index.meta().source
            ),
            count: None,
            hint: Some(
                "Scan the tree with duscope scan --save to judge its change times too".to_owned(),
            ),
        });
    }
    write_ranked(
        prepared,
        &args.walk,
        "stale",
        None,
        &rows,
        warnings,
        Some(&hash),
        output,
        stream,
    )
}

/// `caches`: each cache by default, each project's with `--by-project`.
pub fn caches(args: &CachesArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    caches_written(args, index_dir, output, output.streams())
        .map_err(|e| attrs_of_named(e, &args.walk, &args.index, args.cursor.is_some()))
}

/// Refuses a saved scan taken with `--exclude-caches`, as the flag is
/// refused: it holds none of the caches' bytes. Only `--scan` names one;
/// the default source passes over a scan of other options.
fn refuse_scan_without_caches(source: &Source) -> Result<(), Failure> {
    let Source::Saved { index, .. } = source else {
        return Ok(());
    };
    if !duscope_core::rescan::options(index).is_ok_and(|(options, _)| options.exclude_caches) {
        return Ok(());
    }
    let id = source.scan_id().unwrap_or_default();
    Err(Failure::new(
        Exit::Usage,
        "usage",
        format!(
            "scan {id} was taken with --exclude-caches, which leaves out the directories caches \
             lists"
        ),
    )
    .hint("Run duscope caches without --scan to scan the path afresh"))
}

/// `caches`, its rows streamed when `stream` ([`write_ranked`]).
fn caches_written(
    args: &CachesArgs,
    index_dir: Option<&Path>,
    output: &Output,
    stream: bool,
) -> Result<(), Failure> {
    // A scan that leaves the caches out holds none of their bytes.
    if args.walk.exclude_caches {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            "caches lists the directories --exclude-caches leaves out, so the two do not go together",
        )
        .hint("Run duscope caches without --exclude-caches"));
    }
    let (rules, rules_held) = scan::cache_rules_held(
        args.walk.caches_extra.as_deref(),
        args.walk.caches_extra_at.as_deref(),
    )?;
    let listed = if args.by_project {
        output.fields_first::<ProjectEntry>("caches --by-project")?
    } else {
        output.fields_first::<CacheEntry>("caches")?
    };
    if listed {
        return Ok(());
    }
    if args.by_project && args.cursor.is_some() {
        return Err(core_failure(CoreError::InvalidCursor(
            "caches --by-project does not page: --cursor pages top, stale and caches".to_owned(),
        )));
    }
    query_limit(Some(&args.query), output)?;
    kinds_listed(&args.query, RowKinds::Caches)?;
    let (cursor, index) = cursor_of(args.cursor.as_deref(), &args.index)?;
    let source = source::source(&args.walk, &index, index_dir)?;
    refuse_scan_without_caches(&source)?;
    let mut prepared = prepare_at(
        source,
        &args.walk,
        Some(&args.query),
        output,
        args.max_depth,
        Owns {
            min_size: true,
            older_than: false,
        },
        cursor.as_ref().and_then(|given| given.now),
    )?;
    // --min-size is the query's own, with its default; by project, it is a
    // project's total.
    let min_size = args
        .query
        .min_size
        .unwrap_or(query::caches::DEFAULT_MIN_SIZE);
    let given = &mut prepared.filters.given;
    given.insert(0, format!("--min-size={min_size}"));
    if args.loose {
        given.push("--loose".to_owned());
    }
    let verb = if args.by_project {
        "caches --by-project"
    } else {
        "caches"
    };
    // The rules decide which directories are rows: a cursor of other
    // rules, by the bytes of the `[caches] extra` table, pages another list.
    let held = rules_held.unwrap_or_default();
    let hash = page_hash(&prepared, verb, None, &[&held]);
    let after = cursor
        .as_ref()
        .map(|cursor| check_cursor(cursor, &prepared, &hash))
        .transpose()?;
    let source = &prepared.source;
    let holds = |dir: &Path, name: &str| source.holds_file(dir, name);
    let q = CachesQuery {
        caches: &rules,
        above: &holds,
        loose: args.loose,
        min_size,
        filters: prepared.filters.clone(),
        sort: prepared.sort,
        reverse: prepared.reverse,
        limit: prepared.limit,
        size: prepared.size,
        after,
    };
    let (walk, depth, extra) = (&args.walk, None, Vec::new());
    if args.by_project {
        let rows = query::project_rows(&*source.view(), &q);
        write_ranked(
            prepared, walk, verb, depth, &rows, extra, None, output, stream,
        )
    } else {
        let rows = query::cache_rows(&*source.view(), &q);
        check_seen(q.after.as_ref(), rows.total_count)?;
        write_ranked(
            prepared,
            walk,
            verb,
            depth,
            &rows,
            extra,
            Some(&hash),
            output,
            stream,
        )
    }
}

/// `--cursor`, decoded before any saved scan is read, and the saved scans
/// to read: the one the cursor pages, unless `--scan` names one (which
/// must be the same scan). Only `top`, `stale` and `caches` take the flag:
/// the other verbs do not page.
fn cursor_of(
    cursor: Option<&str>,
    index: &IndexArgs,
) -> Result<(Option<Given>, IndexArgs), Failure> {
    let mut index = index.clone();
    let Some(text) = cursor else {
        return Ok((None, index));
    };
    let (cursor, now) = Cursor::decode_at(text).map_err(core_failure)?;
    // A cursor duscope writes names its scan by the whole id; anything
    // else (a prefix, `latest`, a path) is no cursor of duscope's, not a
    // `--scan` given.
    if ScanId::parse(&cursor.scan).is_none() {
        return Err(core_failure(CoreError::InvalidCursor(
            "--cursor does not name a saved scan by its id".to_owned(),
        )));
    }
    if index.scan.is_none() {
        index.scan = Some(cursor.scan.clone());
    }
    Ok((Some(Given { cursor, now }), index))
}

/// The hash a cursor carries of the query it pages, as resolved: the
/// verb, the path, the depth, the sort, the size kind (which a size filter
/// reads whatever the sort), the instant the first page read as now, the
/// instants its time filters resolved to (a bare date's local midnight
/// moves with the zone), the filters as given, and the verb's own switches
/// (`shape`).
fn page_hash(prepared: &Prepared, verb: &str, depth: Option<u32>, shape: &[&str]) -> String {
    let path = prepared
        .source
        .view()
        .root_path()
        .to_string_lossy()
        .into_owned();
    let depth = depth.map(|d| d.to_string()).unwrap_or_default();
    let sort = prepared.sort.describe(prepared.size, prepared.reverse);
    let now = prepared.now.to_string();
    let instant = |at: Option<i64>| at.map(|ns| ns.to_string()).unwrap_or_default();
    let (after, before) = (
        instant(prepared.filters.after),
        instant(prepared.filters.before),
    );
    let mut parts: Vec<&str> = vec![
        verb,
        &path,
        &depth,
        &sort,
        prepared.size.as_str(),
        &now,
        &after,
        &before,
    ];
    parts.extend(prepared.filters.given.iter().map(String::as_str));
    // Between the filters and the switches, so neither runs into the other.
    parts.push("\u{1}");
    parts.extend(shape);
    query_hash(parts)
}

/// The key the page `given` names starts after, when the cursor is this
/// command's: of the scan it reads, its query as its first page resolved
/// it, and a row of it.
fn check_cursor(given: &Given, prepared: &Prepared, hash: &str) -> Result<After, Failure> {
    let invalid = |why: &str| core_failure(CoreError::InvalidCursor(format!("--cursor {why}")));
    let cursor = &given.cursor;
    if given.now.is_none() {
        return Err(invalid(
            "was written by an earlier duscope, and does not say when its first page was asked",
        ));
    }
    if prepared.source.scan_id().as_deref() != Some(cursor.scan.as_str()) {
        return Err(invalid(
            "pages another scan than the one this command reads",
        ));
    }
    if cursor.filters != hash {
        return Err(invalid(
            "pages another query: the verb, path, depth, sort, size and filters must be the \
             ones that returned it, read in the same zone",
        ));
    }
    let view = prepared.source.view();
    if !query::after_fits(&*view, &cursor.after, prepared.sort, prepared.size) {
        return Err(invalid("names no row of this scan"));
    }
    Ok(cursor.after)
}

/// Refuses a cursor whose count of the rows before its page does not fall
/// within the list it pages, of `total` rows: a cursor is written after at
/// least one row, and only while rows remain. Checked once the list is
/// counted: on a saved scan's plans the count alone is read for such a
/// cursor, never the rows up to it ([`query::ranked_page`]).
fn check_seen(after: Option<&After>, total: u64) -> Result<(), Failure> {
    match after {
        Some(after) if after.seen == 0 || after.seen >= total => {
            Err(core_failure(CoreError::InvalidCursor(format!(
                "--cursor counts {} rows before its page, and this list has {total}",
                after.seen
            ))))
        }
        _ => Ok(()),
    }
}

/// Scans' common preparation: the size kind, now, the filters, the limit
/// and the sort; `--strict` turns a partial read (directories it could not
/// read, entries it could not examine) into exit 4.
fn prepare(
    source: Source,
    walk: &WalkArgs,
    args: Option<&QueryArgs>,
    output: &Output,
    max_depth: Option<u32>,
    owns: Owns,
) -> Result<Prepared, Failure> {
    prepare_at(source, walk, args, output, max_depth, owns, None)
}

/// [`prepare`], with now `asked` where a cursor carries the instant its
/// first page read as now, which every relative time is measured from;
/// otherwise the clock (or `--test-now`). `max_depth` is the `--max-depth`
/// of a verb that filters by depth (`by-type`, `stale`, `caches`).
fn prepare_at(
    source: Source,
    walk: &WalkArgs,
    args: Option<&QueryArgs>,
    output: &Output,
    max_depth: Option<u32>,
    owns: Owns,
    asked: Option<i64>,
) -> Result<Prepared, Failure> {
    if args.is_some_and(|a| a.strict) {
        let partial = source.partial_read();
        if partial.count() > 0 {
            return Err(Failure::new(
                Exit::Permission,
                "permission_denied",
                format!("{}, and --strict asks for all of them", partial.said()),
            )
            .hint("Run without --strict to accept totals that leave them out"));
        }
    }
    let now = match asked {
        Some(now) => now,
        None => scan::now(walk)?,
    };
    let (filters, tz_unavailable) = match args {
        Some(args) => glob_budget(args).and_then(|()| filters(args, now, max_depth, owns))?,
        None => (Filters::default(), false),
    };
    if filters.needs_full() && !source.view().full_attrs() {
        return Err(core_failure(CoreError::AttrsNotCollected(
            "--time atime or btime",
        )));
    }
    if let Source::Saved { index, .. } = &source {
        import_ages(index, &filters, owns, args)?;
    }
    let mut warnings = Vec::new();
    if tz_unavailable {
        warnings.push(tz_unavailable_warning(std::env::var_os("TZ").as_deref()));
    }
    let limit = query_limit(args, output)?;
    Ok(Prepared {
        size: scan::size_kind(walk),
        now,
        filters,
        limit,
        sort: match args.and_then(|a| a.sort) {
            None | Some(SortKey::Size) => query::SortKey::Size,
            Some(SortKey::Count) => query::SortKey::Count,
            Some(SortKey::Mtime) => query::SortKey::Mtime,
            Some(SortKey::Path) => query::SortKey::Path,
        },
        reverse: args.is_some_and(|a| a.reverse),
        warnings,
        source,
    })
}

/// Refuses an age question a saved import cannot answer, as a scan without
/// `--attrs full` refuses one of access times: any, where the import's file
/// gave no modification times (ncdu's export without `-e`); one of change
/// times, which no file an import reads gives. `stale` asks one
/// (`owns.older_than`), and so do `--older-than`, `--newer-than`,
/// `--since`, `--until` and `--sort mtime`.
fn import_ages(
    index: &duscope_core::index::Index,
    filters: &Filters,
    owns: Owns,
    args: Option<&QueryArgs>,
) -> Result<(), Failure> {
    let dated = filters.before.is_some() || filters.after.is_some();
    let sorted = args.is_some_and(|a| matches!(a.sort, Some(SortKey::Mtime)));
    let id = &index.meta().scan_id;
    let source = &index.meta().source;
    if index.times_absent() && (owns.older_than || dated || sorted) {
        let flag = filters.given.iter().find_map(|given| {
            ["--older-than", "--newer-than", "--since", "--until"]
                .into_iter()
                .find(|flag| given.starts_with(flag))
        });
        let asked = match (owns.older_than, flag) {
            (true, _) => "stale",
            (false, Some(flag)) => flag,
            (false, None) => "--sort mtime",
        };
        return Err(Failure::new(
            Exit::Runtime,
            "attrs_not_collected",
            format!(
                "{asked} needs modification times, and saved scan {id} holds none: it is an \
                 import ({source}) of a file that gave none"
            ),
        )
        .hint(
            "Export the tree again with ncdu -e -o FILE and import that file, or scan it with \
             duscope scan --save",
        ));
    }
    if dated && filters.time == TimeField::Ctime && !index.holds_ctimes() {
        return Err(Failure::new(
            Exit::Runtime,
            "attrs_not_collected",
            format!(
                "--time ctime needs change times, and saved scan {id} holds none: it is an \
                 import ({source}), and no file an import reads gives them"
            ),
        )
        .hint("Rerun the command with --time mtime, or scan the tree with duscope scan --save"));
    }
    Ok(())
}

/// [`limit`] of a list verb's flags; a verb without them (`scan`) takes
/// the default.
fn query_limit(args: Option<&QueryArgs>, output: &Output) -> Result<Option<usize>, Failure> {
    limit(
        args.and_then(|a| a.limit),
        args.and_then(|a| a.configured_limit.as_ref()),
        args.is_some_and(|a| a.all),
        output,
    )
}

/// The rows a list returns: every row under `--all`; else `typed`, the
/// `--limit` typed, which holds for a stream too; else every row of a
/// stream (`--format ndjson`), which has no default limit for the
/// configuration file's to stand in for; else `configured`, the file's
/// `limit`, else 25. A limit is at most 100 unless `-o FILE` or a stream
/// takes the rows: past it, a usage error raised before the scan, that
/// names the flag or the file's line.
pub(super) fn limit(
    typed: Option<usize>,
    configured: Option<&Configured<usize>>,
    all: bool,
    output: &Output,
) -> Result<Option<usize>, Failure> {
    let stream = output.format == Format::Ndjson;
    if all || (stream && typed.is_none()) {
        return Ok(None);
    }
    let too_many = |asked: usize| asked > MAX_LIMIT && output.file.is_none() && !stream;
    let more = |asked: usize| format!("{asked} is more than the {MAX_LIMIT} rows a list returns");
    match (typed, configured) {
        // A file takes any number of rows.
        (Some(asked), _) if too_many(asked) => Err(Failure::new(
            Exit::Usage,
            "usage",
            format!("--limit {}", more(asked)),
        )
        .hint(
            "Rerun duscope with --format ndjson or -o FILE to take that many rows, or with --all \
             in place of --limit for every row",
        )),
        (Some(asked), _) => Ok(Some(asked)),
        (None, Some(set)) if too_many(set.value) => Err(set.refused(&more(set.value))),
        (None, Some(set)) => Ok(Some(set.value)),
        (None, None) => Ok(Some(DEFAULT_LIMIT)),
    }
}

/// What is wrong with a pattern, from the `regex` crate's text about it, for
/// a failure's message, which is one sentence. That text draws the pattern
/// over several lines with a caret under the mistake, and its last line says
/// what the mistake is (`error: unclosed group`); its other error, a pattern
/// too large to compile, is one line already.
fn regex_mistake(text: &str) -> &str {
    let last = text.rsplit('\n').next().unwrap_or(text);
    last.strip_prefix("error: ").unwrap_or(last)
}

/// `--type`'s name of `kind`.
fn kind_name(kind: KindArg) -> &'static str {
    match kind {
        KindArg::File => "file",
        KindArg::Dir => "dir",
        KindArg::Symlink => "symlink",
        KindArg::Other => "other",
    }
}

/// What a list verb's rows are, which says the kinds `--type` can keep.
#[derive(Debug, Clone, Copy)]
enum RowKinds {
    /// `top`: directories.
    TopDirs,
    /// `top --files`: files, symbolic links and other entries that are
    /// not directories.
    TopFiles,
    /// `by-type`: the classes of the entries it counts, which are not
    /// directories.
    ByType,
    /// `stale`: entries that are not directories.
    Stale,
    /// `caches`: directories.
    Caches,
}

impl RowKinds {
    /// Whether a row can be of kind `kind`.
    fn holds(self, kind: KindArg) -> bool {
        match self {
            RowKinds::TopDirs | RowKinds::Caches => kind == KindArg::Dir,
            RowKinds::TopFiles | RowKinds::ByType | RowKinds::Stale => kind != KindArg::Dir,
        }
    }
}

/// Refuses a `--type` that names only kinds the verb's rows never are,
/// which would list nothing whatever the tree holds. One that names a
/// kind they can be besides is taken as it is: the others keep nothing.
fn kinds_listed(args: &QueryArgs, rows: RowKinds) -> Result<(), Failure> {
    if args.kinds.is_empty() || args.kinds.iter().any(|&kind| rows.holds(kind)) {
        return Ok(());
    }
    let given: Vec<&str> = args.kinds.iter().map(|&kind| kind_name(kind)).collect();
    let given = given.join(",");
    let (why, hint) = match rows {
        RowKinds::TopDirs => (
            "top lists directories unless --files is given",
            "Rerun duscope top with --files to list files",
        ),
        RowKinds::TopFiles => (
            "top --files lists files, not directories",
            "Rerun duscope top without --files to list directories",
        ),
        RowKinds::ByType => (
            "by-type counts files, not directories",
            "Rerun duscope by-type with --type file, symlink or other, or without --type",
        ),
        RowKinds::Stale => (
            "stale lists files, not directories",
            "Rerun duscope stale with --type file, symlink or other, or without --type",
        ),
        RowKinds::Caches => (
            "caches lists directories",
            "Rerun duscope caches with --type dir, or without --type",
        ),
    };
    Err(Failure::new(
        Exit::Usage,
        "usage",
        format!("--type {given} keeps no row: {why}"),
    )
    .hint(hint))
}

/// A tool call's own globs, counted before any is compiled: at most
/// [`CHECKED_GLOBS`] of them and [`CHECKED_GLOB_TEXT`] bytes, `--glob` and
/// `--exclude` together. What they hold while they are parsed grows with
/// their number, about 5 KiB a glob however short, and with their text, as
/// does the time matching them takes (P5-SEC-08). The tools' schemas refuse
/// more than 1,024 in one argument before they become arguments. From a
/// shell nothing is counted.
fn glob_budget(args: &QueryArgs) -> Result<(), Failure> {
    let globs = args.glob.len() + args.exclude.len();
    if globs > CHECKED_GLOBS && duscope_core::live::is_checked() {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            format!(
                "--glob and --exclude hold {globs} globs together, more than the \
                 {CHECKED_GLOBS} an MCP tool call compiles"
            ),
        )
        .hint("Send fewer globs in exclude and glob"));
    }
    let text = args
        .glob
        .iter()
        .chain(&args.exclude)
        .map(String::len)
        .sum::<usize>();
    if text > CHECKED_GLOB_TEXT && duscope_core::live::is_checked() {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            format!(
                "--glob and --exclude hold {text} bytes of globs together, more than the \
                 {CHECKED_GLOB_TEXT} an MCP tool call compiles"
            ),
        )
        .hint("Send fewer or shorter globs in exclude and glob"));
    }
    Ok(())
}

/// `tz_unavailable`: a date was read as midnight UTC, for want of the
/// local zone. `tz` is the `TZ` variable: set and not empty, it names the
/// zone (the system's own is then never asked), so the warning names its
/// value. A typo makes it unreadable, and so does a system that lacks the
/// zone, or has no zoneinfo at all (a slim container, which is given its
/// zone by `TZ`): the value does not say which, so the hint covers both.
/// Unset, the system has no zoneinfo for its own zone.
fn tz_unavailable_warning(tz: Option<&OsStr>) -> Warning {
    let (message, hint) = match tz.filter(|tz| !tz.is_empty()) {
        Some(tz) => (
            format!(
                "TZ={:?} names no zone the system can read; dates were read as UTC",
                tz.to_string_lossy()
            ),
            "Check the zone's name, install the tzdata package if the system has no zoneinfo, \
             or give dates in RFC 3339",
        ),
        None => (
            "the system has no zoneinfo for the local zone; dates were read as UTC".to_owned(),
            "Install the tzdata package, or give dates in RFC 3339",
        ),
    };
    Warning {
        code: "tz_unavailable",
        message,
        count: None,
        hint: Some(hint.to_owned()),
    }
}

/// The shared filters the flags ask for, with each as given; and whether
/// a date was read as UTC for want of zoneinfo.
fn filters(
    args: &QueryArgs,
    now: i64,
    max_depth: Option<u32>,
    owns: Owns,
) -> Result<(Filters, bool), Failure> {
    let usage = |flag: &str, e: String| Failure::new(Exit::Usage, "usage", format!("{flag} {e}"));
    let mut f = Filters::default();
    if !args.glob.is_empty() {
        f.glob = Some(
            query::globs(args.glob.iter().map(String::as_str)).map_err(|e| usage("--glob", e))?,
        );
        f.given
            .extend(args.glob.iter().map(|g| format!("--glob={g}")));
    }
    if let Some(re) = &args.regex {
        let refused = |e: String| usage("--regex", format!("{re:?}: {}", regex_mistake(&e)));
        f.regex = Some(Regex::new(re).map_err(|e| refused(e.to_string()))?);
        f.given.push(format!("--regex={re}"));
    }
    if args.invert {
        f.invert = true;
        f.given.push("--invert".to_owned());
    }
    if !args.exclude.is_empty() {
        f.exclude = Some(
            query::globs(args.exclude.iter().map(String::as_str))
                .map_err(|e| usage("--exclude", e))?,
        );
        f.given
            .extend(args.exclude.iter().map(|g| format!("--exclude={g}")));
    }
    if !args.kinds.is_empty() {
        f.kinds = args.kinds.iter().map(|&k| kind_name(k)).collect();
        f.given.push(format!("--type={}", f.kinds.join(",")));
    }
    if !owns.min_size
        && let Some(min) = args.min_size
    {
        f.min_size = Some(min);
        f.given.push(format!("--min-size={min}"));
    }
    if let Some(max) = args.max_size {
        f.max_size = Some(max);
        f.given.push(format!("--max-size={max}"));
    }
    if let Some(min) = args.min_depth {
        f.min_depth = Some(min);
        f.given.push(format!("--min-depth={min}"));
    }
    if let Some(max) = max_depth {
        f.max_depth = Some(max);
        f.given.push(format!("--max-depth={max}"));
    }
    f.time = match args.time {
        TimeArg::Mtime => TimeField::Mtime,
        TimeArg::Atime => TimeField::Atime,
        TimeArg::Ctime => TimeField::Ctime,
        TimeArg::Btime => TimeField::Btime,
    };
    let mut tz_unavailable = false;
    if !owns.older_than
        && let Some(age) = &args.older_than
    {
        let ns = timegrammar::parse_age(age).map_err(|e| usage("--older-than", e))?;
        f.before = Some(now.saturating_sub(ns));
        f.given.push(format!("--older-than={age}"));
    }
    if let Some(age) = &args.newer_than {
        let ns = timegrammar::parse_age(age).map_err(|e| usage("--newer-than", e))?;
        f.after = Some(now.saturating_sub(ns));
        f.given.push(format!("--newer-than={age}"));
    }
    // A text of neither form a date takes is shown the two forms; one of
    // the right shape that makes no date, or a date past the range, is told
    // so by the message alone.
    let refused_date = |flag: &str, date: &str, e: String| {
        let refused = usage(flag, e);
        if timegrammar::date_shaped(date) {
            refused
        } else {
            refused.hint(format!(
                "Give a time with its offset, as in {flag} 2026-12-23T09:00:00Z or \
                 {flag} 2026-12-23T09:00:00+01:00, or a day alone, as in {flag} 2026-12-23"
            ))
        }
    };
    if let Some(date) = &args.since {
        let d = timegrammar::parse_date(date).map_err(|e| refused_date("--since", date, e))?;
        tz_unavailable |= d.tz_unavailable;
        f.after = Some(f.after.map_or(d.ns, |a| a.max(d.ns)));
        f.given.push(format!("--since={date}"));
    }
    if let Some(date) = &args.until {
        let d = timegrammar::parse_date(date).map_err(|e| refused_date("--until", date, e))?;
        tz_unavailable |= d.tz_unavailable;
        f.before = Some(f.before.map_or(d.ns, |b| b.min(d.ns)));
        f.given.push(format!("--until={date}"));
    }
    if (f.before.is_some() || f.after.is_some()) && f.time != TimeField::Mtime {
        let name = match f.time {
            TimeField::Mtime => "mtime",
            TimeField::Atime => "atime",
            TimeField::Ctime => "ctime",
            TimeField::Btime => "btime",
        };
        f.given.push(format!("--time={name}"));
    }
    Ok((f, tz_unavailable))
}

/// The envelope of a verb's page, the footer for people, and the source
/// back.
// The parts of an envelope, each from where the verb has it.
#[allow(clippy::too_many_arguments)]
fn envelope<T: Hinted>(
    prepared: Prepared,
    walk: &WalkArgs,
    verb: &'static str,
    depth: Option<u32>,
    page: Page<T>,
    extra: Vec<Warning>,
    hash: Option<&str>,
    output: &Output,
) -> (Envelope<T>, String, Source) {
    let Prepared {
        source,
        size,
        now,
        filters,
        limit,
        sort,
        reverse,
        warnings: flag_warnings,
    } = prepared;
    let block = source.scan_block(walk, size, Some(source::LISTED_EXCLUDED));
    let footer = source.footer(&block, output);
    let mut warnings = source.warnings(walk);
    // A list verb takes --strict; the rows of scan, rescan and import do not.
    if !matches!(verb, "scan" | "rescan" | "import") {
        scan::offer_strict(&mut warnings);
    }
    warnings.extend(flag_warnings);
    warnings.extend(extra);
    let returned_count = page.entries.len() as u64;
    // The next page's cursor: a saved scan's (or one this command saves),
    // for a verb that pages, when rows remain; with the instant this page
    // read as now, which the next measures relative times from.
    let next_cursor = match (page.next, hash, &block.id) {
        (Some(after), Some(hash), Some(scan)) => Some(
            Cursor {
                scan: scan.clone(),
                after,
                filters: hash.to_owned(),
            }
            .encode_at(now),
        ),
        _ => None,
    };
    let truncated = page.truncated;
    // The path the rows are under: the scan's root, or the path inside a
    // saved scan's root.
    let path = source.view().root_path().to_string_lossy().into_owned();
    warnings.extend(source::excluded_truncated(&block, Some(&path)));
    let mut envelope = Envelope {
        ok: true,
        schema_version: SCHEMA_VERSION,
        tool: Tool::CURRENT,
        scan: block,
        query: QueryBlock {
            command: verb,
            path,
            depth,
            limit: limit.map(|l| l as u64),
            sort: sort.describe(size, reverse),
            filters: filters.given,
        },
        entries: page.entries,
        returned_count,
        total_count: page.total_count,
        truncated,
        next_cursor,
        warnings,
        next: Vec::new(),
    };
    envelope.next = next::list(&envelope, source.index_file().as_deref());
    (envelope, footer, source)
}

/// `footer`, the one line for people, led by how many of the rows the query
/// matched the page shows, where it shows fewer (`2 of 143 rows shown ·
/// …`): `--limit`, or a page, left rows out, which the table and `--plain`
/// say as JSON's `returned_count` and `total_count` do. `envelope` has its
/// counts: a streamed page's rows are counted before they are written.
pub(super) fn shown<T>(footer: String, envelope: &Envelope<T>) -> String {
    if envelope.returned_count < envelope.total_count {
        format!(
            "{} of {} rows shown · {footer}",
            crate::out::thousands(envelope.returned_count),
            crate::out::thousands(envelope.total_count)
        )
    } else {
        footer
    }
}

/// `scan_age`: the scan finished longer ago than a tenth of the window
/// `stale` asks about (`older`, `older_than` nanoseconds), both read on the
/// clock the scan was timed by. A fresh scan never is. The hint is the
/// source's, [`scan_age_hint`].
fn scan_age(now: i64, finished_ns: i64, older_than: i64, older: &str) -> Option<Warning> {
    let age = now.saturating_sub(finished_ns);
    (age > older_than / 10).then(|| Warning {
        code: "scan_age",
        message: format!(
            "the scan is {} old, more than a tenth of the {older} window",
            age_said(age)
        ),
        count: None,
        hint: None,
    })
}

/// An age in nanoseconds as people read it: whole hours from an hour on
/// (`456 h`), whole minutes under an hour (`17 min`), and `under a minute`
/// under that, where a window of `0h` warns.
fn age_said(ns: i64) -> String {
    const MINUTE: i64 = 60_000_000_000;
    const HOUR: i64 = 60 * MINUTE;
    if ns >= HOUR {
        format!(
            "{} h",
            crate::out::thousands(u64::try_from(ns / HOUR).unwrap_or(0))
        )
    } else if ns >= MINUTE {
        format!("{} min", ns / MINUTE)
    } else {
        "under a minute".to_owned()
    }
}

/// `scan_age`'s hint: `stale` reads the same saved scan however often it
/// runs, so the command that measures the tree again comes first, a rescan
/// of the saved scan or, for an import, a new scan of its root. A fresh
/// scan, never old, has none.
fn scan_age_hint(source: &Source) -> Option<String> {
    let Source::Saved { index, .. } = source else {
        return None;
    };
    Some(format!(
        "Run {}, then duscope stale again, to measure from a fresh scan",
        super::clean::measure_again(index)
    ))
}

/// What judged files by their access times: `stale --atime`, or `top`
/// and `tree` under `--time atime` with a bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Judged {
    Stale,
    Listed,
}

/// A volume the scan entered, as `atime_unreliable` weighs it.
pub(super) struct Entered {
    pub(super) mount_point: String,
    pub(super) read_only: bool,
    pub(super) options: Vec<String>,
    pub(super) atime_updates: Option<AtimeUpdates>,
}

/// The age under which a volume whose reads move its access times at most
/// once a day can miss a read: two days, in nanoseconds.
const DAILY_LAG: i64 = 2 * 86_400 * 1_000_000_000;

/// `atime_unreliable` from the volumes `volumes` of a fresh scan that it
/// entered ([`lagging_atime`]).
pub(super) fn atime_unreliable(
    volumes: &[VolumeInfo],
    age: i64,
    judged: Judged,
) -> Option<Warning> {
    lagging_atime(
        volumes.iter().filter(|v| v.entered()).map(|v| Entered {
            mount_point: v.mount_point.display().to_string(),
            read_only: v.read_only,
            options: v.options.clone(),
            atime_updates: v.atime_updates,
        }),
        age,
        judged,
    )
}

/// `atime_unreliable`: the volumes the scan entered whose access times
/// may not show a read in the `age` (nanoseconds) the files were judged
/// over, each by how reads move them there. None on a volume where every
/// read moves them; on one where a read moves them at most once a day,
/// only for an age under two days; on one where only the first read after
/// a change moves them, `stale` kept a file only when no read followed its
/// last change, which the message says; and on one where no read moves
/// them. A volume of a scan saved before that was recorded warns where it
/// is mounted `noatime`, `relatime` or `lazytime`.
pub(super) fn lagging_atime(
    entered: impl Iterator<Item = Entered>,
    age: i64,
    judged: Judged,
) -> Option<Warning> {
    let lagging: Vec<(String, Option<AtimeUpdates>)> = entered
        .filter_map(|v| {
            let at = &v.mount_point;
            let message = match v.atime_updates {
                Some(AtimeUpdates::EveryRead) => return None,
                Some(AtimeUpdates::Daily) if age >= DAILY_LAG => return None,
                Some(AtimeUpdates::Daily) => format!(
                    "{at} is mounted relatime, so a read moves its access times at most once a day"
                ),
                Some(AtimeUpdates::FirstRead) => match judged {
                    Judged::Stale => format!(
                        "only the first read after a change moves the access times on {at}, so \
                         stale kept a file there only when no read followed its last change"
                    ),
                    Judged::Listed => format!(
                        "only the first read after a change moves the access times on {at}, so a \
                         file read again since shows that first read"
                    ),
                },
                Some(AtimeUpdates::Never) => format!(
                    "{at} is mounted {}, so reads never move its access times",
                    if v.read_only { "read-only" } else { "noatime" }
                ),
                None => {
                    let option = v
                        .options
                        .iter()
                        .find(|o| matches!(o.as_str(), "noatime" | "relatime" | "lazytime"))?;
                    format!("{at} is mounted {option}, so its access times lag reads")
                }
            };
            Some((message, v.atime_updates))
        })
        .collect();
    let message = match lagging.as_slice() {
        [] => return None,
        [(message, _)] => message.clone(),
        more => {
            let first_read = more
                .iter()
                .filter(|(_, fact)| *fact == Some(AtimeUpdates::FirstRead))
                .count();
            let kept = if judged == Judged::Stale && first_read > 0 {
                format!(
                    "; on {first_read} of them stale kept a file only when no read followed its \
                     last change"
                )
            } else {
                String::new()
            };
            format!(
                "{} volumes the scan entered do not move access times on every read{kept}",
                more.len()
            )
        }
    };
    let hint = match judged {
        Judged::Stale => {
            "Run duscope stale without --atime, which judges files by their modification and \
             change times"
        }
        Judged::Listed => {
            "Run the query with --time mtime, which judges files by their modification times"
        }
    };
    Some(Warning {
        code: "atime_unreliable",
        message,
        count: Some(lagging.len() as u64),
        hint: Some(hint.to_owned()),
    })
}

/// `atime_unreliable` for `top` and `tree` judging files by their access
/// times (`--time atime` with a bound), over the age of the latest bound:
/// among the warnings the flags raise.
fn listed_atime(prepared: &mut Prepared) {
    let filters = &prepared.filters;
    if filters.time != TimeField::Atime {
        return;
    }
    let Some(bound) = filters.after.max(filters.before) else {
        return;
    };
    let age = prepared.now.saturating_sub(bound);
    let warning = prepared.source.atime_unreliable(age, Judged::Listed);
    prepared.warnings.extend(warning);
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    use clap::Parser;
    use duscope_core::query::{
        self, ByTypeQuery, CachesQuery, Page, StaleQuery, TreeQuery, TreeView, timegrammar,
    };
    use duscope_walk::{AtimeUpdates, Normalization, Skip, VolumeClass, VolumeInfo};

    use super::Judged::{Listed, Stale};
    use super::{
        Owns, Ranked, atime_unreliable, by_type_written, caches_written, classes, prepare, reused,
        scan, scan_age, source, stale_written, top_asked, top_written, tree_written, write_ranked,
    };
    use crate::cli::{Cli, Verb};
    use crate::out::{Capture, Fields, Format, Output, Units};
    use crate::verbs::Failure;

    const HOUR: i64 = 3_600_000_000_000;
    const DAY: i64 = 24 * HOUR;

    #[test]
    fn p5_cli_09_the_help_states_the_row_limits() {
        use clap::CommandFactory;
        let mut command = Cli::command();
        command.build();
        let said = format!(
            "{} by default, at most {} unless -o FILE (--all for every row)",
            super::DEFAULT_LIMIT,
            super::MAX_LIMIT
        );
        for verb in ["top", "tree", "by-type", "stale", "caches", "diff"] {
            let limit = command
                .find_subcommand(verb)
                .and_then(|v| v.get_arguments().find(|a| a.get_id() == "limit"))
                .and_then(clap::Arg::get_help)
                .map(ToString::to_string)
                .unwrap();
            assert!(limit.contains(&said), "{verb}: {limit}");
        }
    }

    /// A tree of 9 directories and 90 files of assorted sizes (one
    /// directory holding most of its parent's bytes, for cut-through),
    /// saved in `env`'s index directory: its root and the scan's id.
    fn saved_tree(env: &duscope_testkit::TestEnv) -> (PathBuf, String) {
        let root = env.work_dir().canonicalize().unwrap().join("tree");
        let dirs = [
            "a",
            "a/big",
            "a/big/deeper",
            "b",
            "b/c",
            "b/c/d",
            "e e",
            "f-g",
            "f",
        ];
        for dir in dirs {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for i in 0..90usize {
            let dir = dirs[i % dirs.len()];
            let size = if dir == "a/big/deeper" {
                1 << 20
            } else {
                (i * 997) % 20_000
            };
            std::fs::write(root.join(dir).join(format!("{i:02}.txt")), vec![b'x'; size]).unwrap();
        }
        let mut argv: Vec<std::ffi::OsString> = ["duscope", "scan", "--save", "--json"]
            .into_iter()
            .map(Into::into)
            .collect();
        argv.extend([root.clone().into(), "--index-dir".into()]);
        argv.extend([env.index_dir().into(), "--config".into(), "none".into()]);
        let (code, written) = crate::run_captured(argv);
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&written));
        let envelope: serde_json::Value = serde_json::from_slice(&written).unwrap();
        (root, envelope["scan"]["id"].as_str().unwrap().to_owned())
    }

    /// An output in `format` with `fields`, `--header` and `-0` as given,
    /// that writes to the buffer returned beside it.
    fn captured(format: Format, fields: Option<&Fields>, header_null: bool) -> (Output, Capture) {
        let capture = Capture::default();
        let output = Output {
            format,
            color: false,
            units: Units::default(),
            null: header_null,
            header: header_null,
            quiet: true,
            fields: fields.cloned(),
            file: None,
            max_chars: 0,
            spill_dir: None,
            capture: Some(capture.clone()),
        };
        (output, capture)
    }

    /// `top` and `stale`, each written collected and streamed to the same
    /// output, give the same bytes: `ndjson` (every row, the trailer's
    /// counts), with `--fields` and `--detail`, and `--plain` with `--all`,
    /// with `--fields`, `--header` and `-0`, and with a limit.
    #[test]
    fn p2_qry_13_streamed_rows_are_the_collected_rows_byte_for_byte() {
        let env = duscope_testkit::TestEnv::new();
        let (root, id) = saved_tree(&env);
        let dir = env.index_dir();
        let named = |names: &[&str]| Fields::Named(names.iter().map(|&n| n.to_owned()).collect());
        let verbs: [(&str, &[&str], Fields); 3] = [
            (
                "top",
                &["--files"],
                named(&["path", "allocated_bytes", "kind"]),
            ),
            (
                "top",
                &["--depth", "2"],
                named(&["via", "file_count", "path"]),
            ),
            (
                "stale",
                &["--older-than", "0h", "--min-size", "0"],
                named(&["mtime", "nlink", "path"]),
            ),
        ];
        for (verb, flags, fields) in &verbs {
            let shapes: [(Format, Option<&Fields>, bool, &[&str]); 6] = [
                (Format::Ndjson, None, false, &[]),
                (Format::Ndjson, Some(fields), false, &[]),
                (Format::Ndjson, Some(&Fields::Detail), false, &[]),
                (Format::Plain, None, false, &["--all"]),
                (Format::Plain, Some(fields), true, &["--all"]),
                (Format::Plain, None, false, &["--limit", "3"]),
            ];
            for (format, chosen, header_null, extra) in shapes {
                let mut line = vec!["duscope", verb, root.to_str().unwrap(), "--scan", &id];
                line.extend_from_slice(flags);
                line.extend_from_slice(extra);
                let cli = Cli::try_parse_from(&line).unwrap();
                let written = |stream: bool| {
                    let (output, capture) = captured(format, chosen, header_null);
                    match &cli.verb {
                        Some(Verb::Top(args)) => top_written(args, Some(&dir), &output, stream),
                        Some(Verb::Stale(args)) => stale_written(args, Some(&dir), &output, stream),
                        _ => unreachable!(),
                    }
                    .unwrap();
                    capture.take()
                };
                let (collected, streamed) = (written(false), written(true));
                let rows = collected.iter().filter(|&&b| b == b'\n' || b == 0).count();
                assert!(rows >= 3, "{line:?} {format:?}: {rows} lines");
                assert_eq!(
                    String::from_utf8_lossy(&streamed),
                    String::from_utf8_lossy(&collected),
                    "{line:?} {format:?} {chosen:?}"
                );
            }
        }
    }

    /// `top`, `stale` or `scan --reuse` as `cli` asks, on the saved scan in
    /// `dir`, written to `output` as the verb writes it (without `stale`'s
    /// warnings), streamed when `stream`. With `fail_at`, the read of that row
    /// (counted from 1) fails: its id is the one past the scan's last
    /// entry, which the index fails to read as it fails a read of a file
    /// overwritten under it, and from then on every entry reads as empty.
    fn ranked(
        cli: &Cli,
        dir: &Path,
        output: &Output,
        stream: bool,
        fail_at: Option<usize>,
    ) -> Result<(), Failure> {
        let fail = |ids: &mut [u32], view: &dyn TreeView| {
            if let Some(at) = fail_at {
                ids[at - 1] = view.len();
            }
        };
        match &cli.verb {
            Some(Verb::Top(args)) => {
                let source = source::source(&args.walk, &args.index, Some(dir))?;
                let asked = top_asked(
                    source,
                    &args.walk,
                    Some((&args.query, args.depth)),
                    "top",
                    args.files,
                    !args.no_cut_through,
                    None,
                    output,
                )?;
                let view = asked.prepared.source.view();
                let mut rows = query::top_rows(&*view, &asked.q);
                fail(&mut rows.ids, &*view);
                drop(view);
                write_ranked(
                    asked.prepared,
                    &args.walk,
                    "top",
                    asked.listed,
                    &rows,
                    Vec::new(),
                    asked.hash.as_deref(),
                    output,
                    stream,
                )?;
            }
            Some(Verb::Stale(args)) => {
                let source = source::source(&args.walk, &args.index, Some(dir))?;
                let owns = Owns {
                    min_size: true,
                    older_than: true,
                };
                let prepared = prepare(
                    source,
                    &args.walk,
                    Some(&args.query),
                    output,
                    args.max_depth,
                    owns,
                )?;
                let q = StaleQuery {
                    now: prepared.now,
                    older_than: 0,
                    atime: false,
                    first_read: Vec::new(),
                    min_size: 0,
                    filters: prepared.filters.clone(),
                    sort: prepared.sort,
                    reverse: prepared.reverse,
                    limit: prepared.limit,
                    size: prepared.size,
                    after: None,
                };
                let view = prepared.source.view();
                let mut rows = query::stale_rows(&*view, &q).unwrap();
                fail(&mut rows.ids, &*view);
                drop(view);
                write_ranked(
                    prepared,
                    &args.walk,
                    "stale",
                    None,
                    &rows,
                    Vec::new(),
                    None,
                    output,
                    stream,
                )?;
            }
            Some(Verb::Scan(args)) => {
                let age = args.reuse.as_deref().unwrap();
                let source = source::reusable(&args.walk, &args.exclude, age, Some(dir))?.unwrap();
                let asked = top_asked(source, &args.walk, None, "scan", false, true, None, output)?;
                let view = asked.prepared.source.view();
                let mut rows = query::top_rows(&*view, &asked.q);
                fail(&mut rows.ids, &*view);
                drop(view);
                write_ranked(
                    asked.prepared,
                    &args.walk,
                    "scan",
                    asked.listed,
                    &rows,
                    Vec::new(),
                    None,
                    output,
                    stream,
                )?;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    /// A read of the saved scan that fails at row n of a ranked list ends
    /// the streamed rows there: stdout holds the header and the n - 1 rows
    /// before it, each the row the collected list writes, and none built
    /// from the failed read or after it (empty, the scan's root for a
    /// path); `ndjson` has no `end` line, and the error envelope main
    /// writes next is its last line; the failure is `index_corrupt`. A
    /// format that collects the rows (JSON) writes none of them.
    #[test]
    fn p2_qry_13_a_read_that_fails_mid_stream_ends_the_rows_there() {
        let env = duscope_testkit::TestEnv::new();
        let (root, id) = saved_tree(&env);
        let dir = env.index_dir();
        let named = |names: &[&str]| Fields::Named(names.iter().map(|&n| n.to_owned()).collect());
        let verbs: [(&[&str], Fields); 2] = [
            (
                &["top", "--files"],
                named(&["name", "allocated_bytes", "path"]),
            ),
            (&["stale"], named(&["name", "mtime", "path"])),
        ];
        for (verb, fields) in &verbs {
            let mut line = vec!["duscope"];
            line.extend_from_slice(verb);
            line.extend([root.to_str().unwrap(), "--scan", &id, "--all"]);
            let cli = Cli::try_parse_from(&line).unwrap();
            let shapes: [(Format, Option<&Fields>, bool); 4] = [
                (Format::Ndjson, None, false),
                (Format::Ndjson, Some(fields), false),
                (Format::Plain, None, false),
                (Format::Plain, Some(fields), true),
            ];
            for (format, chosen, header_null) in shapes {
                let (output, capture) = captured(format, chosen, header_null);
                ranked(&cli, &dir, &output, false, None).unwrap();
                let whole = capture.take();
                let terminator = if header_null { 0 } else { b'\n' };
                let records: Vec<&[u8]> = whole.split_inclusive(|&b| b == terminator).collect();
                // The lines before the rows (ndjson's header, --header's
                // names) and after them (ndjson's trailer).
                let ndjson = format == Format::Ndjson;
                let before = usize::from(ndjson || header_null);
                let rows = records.len() - before - usize::from(ndjson);
                assert!(rows >= 50, "{line:?} {format:?}: {rows} rows");
                for at in [1, 2, rows / 2, rows] {
                    let shape = format!("{line:?} {format:?} {chosen:?}, row {at} of {rows}");
                    let (output, capture) = captured(format, chosen, header_null);
                    let failure = ranked(&cli, &dir, &output, true, Some(at)).unwrap_err();
                    assert_eq!(failure.code, "index_corrupt", "{shape}");
                    let written = capture.take();
                    assert_eq!(
                        String::from_utf8_lossy(&written),
                        String::from_utf8_lossy(&records[..before + at - 1].concat()),
                        "{shape}"
                    );
                    if ndjson {
                        output.failure(&failure);
                        let error = capture.take();
                        let lines: Vec<serde_json::Value> = written
                            .split_inclusive(|&b| b == b'\n')
                            .chain([error.as_slice()])
                            .map(|line| serde_json::from_slice(line).unwrap())
                            .collect();
                        let (last, lines) = lines.split_last().unwrap();
                        assert_eq!(last["error"]["code"], "index_corrupt", "{shape}");
                        assert_eq!(lines[0]["type"], "scan", "{shape}");
                        for row in &lines[1..] {
                            assert_eq!(row["type"], "entry", "{shape}");
                            assert_ne!(row["name"], "", "{shape}");
                        }
                    } else if chosen.is_some() {
                        // `name` is the first field: no row's is empty.
                        let rows = written.split_inclusive(|&b| b == terminator).skip(before);
                        assert!(rows.into_iter().all(|row| row[0] != b'\t'), "{shape}");
                    }
                }
            }
            // JSON holds its rows for the envelope: a failed read writes
            // none, whether the verb is asked to stream them or not.
            for stream in [false, true] {
                let (output, capture) = captured(Format::Json, None, false);
                let failure = ranked(&cli, &dir, &output, stream, Some(20)).unwrap_err();
                assert_eq!(failure.code, "index_corrupt", "{line:?} {stream}");
                assert!(capture.take().is_empty(), "{line:?} {stream}");
            }
        }
    }

    /// `scan --reuse` checks the saved scan it prints as `top` does: a
    /// read that failed before the rows (of the entry past the scan's
    /// last) writes none of them in any format, and one that fails at row
    /// n of the rows streamed under `ndjson` or `--plain` leaves the n - 1
    /// before it, as [`p2_qry_13_a_read_that_fails_mid_stream_ends_the_rows_there`]
    /// has for `top`; the failure is `index_corrupt`. A read that does not
    /// fail writes the rows the collected list does.
    #[test]
    fn p5_cli_05_scan_reuse_fails_on_a_failed_read_as_top_does() {
        let env = duscope_testkit::TestEnv::new();
        let (root, id) = saved_tree(&env);
        let dir = env.index_dir();
        let line = ["duscope", "scan", root.to_str().unwrap(), "--reuse", "1d"];
        let cli = Cli::try_parse_from(line).unwrap();
        let Some(Verb::Scan(args)) = &cli.verb else {
            unreachable!()
        };
        let saved = || {
            let source = source::reusable(&args.walk, &args.exclude, "1d", Some(&dir));
            let source = source.unwrap().expect("the saved scan answers --reuse");
            assert_eq!(source.scan_id().as_deref(), Some(id.as_str()));
            source
        };
        let fields = Fields::Named(
            ["name", "allocated_bytes", "path"]
                .map(str::to_owned)
                .to_vec(),
        );
        let shapes: [(Format, Option<&Fields>, bool); 5] = [
            (Format::Json, None, false),
            (Format::Ndjson, None, false),
            (Format::Ndjson, Some(&fields), false),
            (Format::Plain, None, false),
            (Format::Plain, Some(&fields), true),
        ];
        for (format, chosen, header_null) in shapes {
            let shape = format!("{format:?} {chosen:?}");
            let (output, capture) = captured(format, chosen, header_null);
            ranked(&cli, &dir, &output, false, None).unwrap();
            let whole = capture.take();
            let (output, capture) = captured(format, chosen, header_null);
            reused(saved(), args, &output).unwrap();
            assert_eq!(
                String::from_utf8_lossy(&capture.take()),
                String::from_utf8_lossy(&whole),
                "{shape}"
            );

            // A read that failed before the first row.
            let source = saved();
            let view = source.view();
            let _ = view.node(view.len());
            drop(view);
            assert!(source.failed(), "{shape}");
            let (output, capture) = captured(format, chosen, header_null);
            let failure = reused(source, args, &output).unwrap_err();
            assert_eq!(failure.code, "index_corrupt", "{shape}");
            assert!(capture.take().is_empty(), "{shape}");

            // One that fails at row n.
            if format == Format::Json {
                let (output, capture) = captured(format, chosen, header_null);
                let failure = ranked(&cli, &dir, &output, true, Some(2)).unwrap_err();
                assert_eq!(failure.code, "index_corrupt", "{shape}");
                assert!(capture.take().is_empty(), "{shape}");
                continue;
            }
            let terminator = if header_null { 0 } else { b'\n' };
            let records: Vec<&[u8]> = whole.split_inclusive(|&b| b == terminator).collect();
            let ndjson = format == Format::Ndjson;
            let before = usize::from(ndjson || header_null);
            let rows = records.len() - before - usize::from(ndjson);
            assert!(rows >= 5, "{shape}: {rows} rows");
            for at in [1, 2, rows / 2, rows] {
                let shape = format!("{shape}, row {at} of {rows}");
                let (output, capture) = captured(format, chosen, header_null);
                let failure = ranked(&cli, &dir, &output, true, Some(at)).unwrap_err();
                assert_eq!(failure.code, "index_corrupt", "{shape}");
                let written = capture.take();
                assert_eq!(
                    String::from_utf8_lossy(&written),
                    String::from_utf8_lossy(&records[..before + at - 1].concat()),
                    "{shape}"
                );
                if ndjson {
                    output.failure(&failure);
                    let error = capture.take();
                    let lines: Vec<serde_json::Value> = written
                        .split_inclusive(|&b| b == b'\n')
                        .chain([error.as_slice()])
                        .map(|line| serde_json::from_slice(line).unwrap())
                        .collect();
                    let (last, lines) = lines.split_last().unwrap();
                    assert_eq!(last["error"]["code"], "index_corrupt", "{shape}");
                    assert_eq!(lines[0]["type"], "scan", "{shape}");
                    for row in &lines[1..] {
                        assert_eq!(row["type"], "entry", "{shape}");
                        assert_ne!(row["name"], "", "{shape}");
                    }
                }
            }
        }
    }

    /// A tree of files of every class, twelve projects each with a
    /// `package.json` and a `node_modules` (four with a `Cargo.toml` and a
    /// `target` as well), and three directories a `CACHEDIR.TAG` marks,
    /// saved in `env`'s index directory: its root and the scan's id.
    fn saved_mixed(env: &duscope_testkit::TestEnv) -> (PathBuf, String) {
        let root = env.work_dir().canonicalize().unwrap().join("mixed");
        let exts = ["rs", "png", "zip", "db", "o", "pdf", "xyz"];
        for i in 0..70usize {
            let dir = root.join(format!("files/d{}", i % 5));
            std::fs::create_dir_all(&dir).unwrap();
            let name = format!("{i:02}.{}", exts[i % exts.len()]);
            std::fs::write(dir.join(name), vec![b'x'; (i * 1543) % 30_000 + 1]).unwrap();
        }
        for p in 0..12usize {
            let project = root.join(format!("projects/p{p:02}"));
            let modules = project.join("node_modules/pkg");
            std::fs::create_dir_all(&modules).unwrap();
            std::fs::write(project.join("package.json"), b"{}").unwrap();
            for f in 0..3 {
                let size = (p + 1) * 4096 + f;
                std::fs::write(modules.join(format!("{f}.js")), vec![b'x'; size]).unwrap();
            }
            if p % 3 == 0 {
                std::fs::write(project.join("Cargo.toml"), b"").unwrap();
                std::fs::create_dir_all(project.join("target/debug")).unwrap();
                let out = vec![b'x'; (p + 2) * 8192];
                std::fs::write(project.join("target/debug/out"), out).unwrap();
            }
        }
        for t in 0..3usize {
            let tagged = root.join(format!("tagged/t{t}"));
            std::fs::create_dir_all(&tagged).unwrap();
            let tag = b"Signature: 8a477f597d28d172789f06886806bc55\n";
            std::fs::write(tagged.join("CACHEDIR.TAG"), tag).unwrap();
            std::fs::write(tagged.join("blob"), vec![b'x'; (t + 1) * 10_000]).unwrap();
        }
        let mut argv: Vec<std::ffi::OsString> = ["duscope", "scan", "--save", "--json"]
            .into_iter()
            .map(Into::into)
            .collect();
        argv.extend([root.clone().into(), "--index-dir".into()]);
        argv.extend([env.index_dir().into(), "--config".into(), "none".into()]);
        let (code, written) = crate::run_captured(argv);
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&written));
        let envelope: serde_json::Value = serde_json::from_slice(&written).unwrap();
        (root, envelope["scan"]["id"].as_str().unwrap().to_owned())
    }

    /// The verbs P2-QRY-14 streams, each with its flags for the tests'
    /// tree and `--fields` naming three of its fields.
    fn streamed_verbs() -> [(&'static [&'static str], Fields); 4] {
        let named = |names: &[&str]| Fields::Named(names.iter().map(|&n| n.to_owned()).collect());
        [
            (
                &["tree", "--depth", "3"],
                named(&["name", "pct_of_parent", "path"]),
            ),
            (
                &["by-type", "--examples", "2"],
                named(&["class", "largest", "file_count"]),
            ),
            (
                &["caches", "--min-size", "0"],
                named(&["name", "rule", "project_root"]),
            ),
            (
                &["caches", "--by-project", "--min-size", "0"],
                named(&["project_root", "caches", "cache_count"]),
            ),
        ]
    }

    /// `tree`, `by-type`, `caches` and `caches --by-project`, each written
    /// collected and streamed to the same output, give the same bytes:
    /// `ndjson` (every row, the trailer's counts), with `--fields` and
    /// `--detail`, and `--plain` with `--all`, with `--fields`, `--header`
    /// and `-0`, and with a limit.
    #[test]
    fn p2_qry_14_streamed_rows_are_the_collected_rows_byte_for_byte() {
        let env = duscope_testkit::TestEnv::new();
        let (root, id) = saved_mixed(&env);
        let dir = env.index_dir();
        for (verb, fields) in &streamed_verbs() {
            let shapes: [(Format, Option<&Fields>, bool, &[&str]); 6] = [
                (Format::Ndjson, None, false, &[]),
                (Format::Ndjson, Some(fields), false, &[]),
                (Format::Ndjson, Some(&Fields::Detail), false, &[]),
                (Format::Plain, None, false, &["--all"]),
                (Format::Plain, Some(fields), true, &["--all"]),
                (Format::Plain, None, false, &["--limit", "3"]),
            ];
            for (format, chosen, header_null, extra) in shapes {
                let mut line = vec!["duscope"];
                line.extend_from_slice(verb);
                line.extend([root.to_str().unwrap(), "--scan", &id]);
                line.extend_from_slice(extra);
                let cli = Cli::try_parse_from(&line).unwrap();
                let written = |stream: bool| {
                    let (output, capture) = captured(format, chosen, header_null);
                    let dir = Some(dir.as_path());
                    match &cli.verb {
                        Some(Verb::Tree(args)) => tree_written(args, dir, &output, stream),
                        Some(Verb::ByType(args)) => by_type_written(args, dir, &output, stream),
                        Some(Verb::Caches(args)) => caches_written(args, dir, &output, stream),
                        _ => unreachable!(),
                    }
                    .unwrap();
                    capture.take()
                };
                let (collected, streamed) = (written(false), written(true));
                let rows = collected.iter().filter(|&&b| b == b'\n' || b == 0).count();
                assert!(rows >= 3, "{line:?} {format:?}: {rows} lines");
                assert_eq!(
                    String::from_utf8_lossy(&streamed),
                    String::from_utf8_lossy(&collected),
                    "{line:?} {format:?} {chosen:?}"
                );
            }
        }
    }

    /// `rows`, with the read of the row at `at` (counted from 1) failing
    /// before the row is built: the read of the id past the scan's last
    /// entry, which the index fails as it fails a read of a file
    /// overwritten under it; from then on every entry reads as empty.
    struct FailAt<'r, R> {
        rows: &'r R,
        at: usize,
    }

    impl<R: Ranked> Ranked for FailAt<'_, R> {
        type Row = R::Row;

        fn len(&self) -> usize {
            self.rows.len()
        }

        fn row(&self, view: &dyn TreeView, at: usize) -> R::Row {
            if at + 1 == self.at {
                view.node(view.len());
            }
            self.rows.row(view, at)
        }

        fn head(&self) -> Page<R::Row> {
            self.rows.head()
        }
    }

    /// `rows` written as `verb` on `prepared`, streamed when `stream`, the
    /// read of row `fail_at` failing ([`FailAt`]).
    fn fail_written<R: Ranked>(
        prepared: super::Prepared,
        walk: &crate::cli::WalkArgs,
        verb: &'static str,
        rows: &R,
        output: &Output,
        stream: bool,
        fail_at: Option<usize>,
    ) -> Result<(), Failure> {
        let none = Vec::new();
        match fail_at {
            Some(at) => {
                let failing = FailAt { rows, at };
                write_ranked(
                    prepared, walk, verb, None, &failing, none, None, output, stream,
                )
            }
            None => write_ranked(prepared, walk, verb, None, rows, none, None, output, stream),
        }
        .map(drop)
    }

    /// `tree`, `by-type` or `caches` as `cli` asks, on the saved scan in
    /// `dir`, its rows written to `output` as the verb writes them,
    /// streamed when `stream`; with `fail_at`, the read of that row
    /// (counted from 1) fails ([`FailAt`]).
    fn listed(
        cli: &Cli,
        dir: &Path,
        output: &Output,
        stream: bool,
        fail_at: Option<usize>,
    ) -> Result<(), Failure> {
        let owns = Owns {
            min_size: true,
            older_than: false,
        };
        match &cli.verb {
            Some(Verb::Tree(args)) => {
                let source = source::source(&args.walk, &args.index, Some(dir))?;
                let query = Some(&args.query);
                let prepared = prepare(source, &args.walk, query, output, None, Owns::default())?;
                let q = TreeQuery {
                    depth: args.depth,
                    min_pct: 0.0,
                    filters: prepared.filters.clone(),
                    sort: prepared.sort,
                    reverse: prepared.reverse,
                    limit: prepared.limit,
                    size: prepared.size,
                };
                let rows = query::tree_rows(&*prepared.source.view(), &q);
                fail_written(prepared, &args.walk, "tree", &rows, output, stream, fail_at)
            }
            Some(Verb::ByType(args)) => {
                let classes = classes(None, "--classes", None)?;
                let source = source::source(&args.walk, &args.index, Some(dir))?;
                let (query, max_depth) = (Some(&args.query), args.max_depth);
                let prepared = prepare(source, &args.walk, query, output, max_depth, owns)?;
                let q = ByTypeQuery {
                    classes: &classes,
                    examples: args.examples.unwrap_or(3),
                    filters: prepared.filters.clone(),
                    limit: prepared.limit,
                    size: prepared.size,
                    sort: prepared.sort,
                    reverse: prepared.reverse,
                };
                let rows = query::by_type_rows(&*prepared.source.view(), &q);
                fail_written(
                    prepared, &args.walk, "by-type", &rows, output, stream, fail_at,
                )
            }
            Some(Verb::Caches(args)) => {
                let rules = scan::cache_rules(None)?;
                let source = source::source(&args.walk, &args.index, Some(dir))?;
                let (query, max_depth) = (Some(&args.query), args.max_depth);
                let prepared = prepare(source, &args.walk, query, output, max_depth, owns)?;
                let saved = &prepared.source;
                let holds = |dir: &Path, name: &str| saved.holds_file(dir, name);
                let q = CachesQuery {
                    caches: &rules,
                    above: &holds,
                    loose: false,
                    min_size: 0,
                    filters: prepared.filters.clone(),
                    sort: prepared.sort,
                    reverse: prepared.reverse,
                    limit: prepared.limit,
                    size: prepared.size,
                    after: None,
                };
                if args.by_project {
                    let rows = query::project_rows(&*saved.view(), &q);
                    let verb = "caches --by-project";
                    fail_written(prepared, &args.walk, verb, &rows, output, stream, fail_at)
                } else {
                    let rows = query::cache_rows(&*saved.view(), &q);
                    fail_written(
                        prepared, &args.walk, "caches", &rows, output, stream, fail_at,
                    )
                }
            }
            _ => unreachable!(),
        }
    }

    /// A read of the saved scan that fails at row n of `tree`, `by-type`,
    /// `caches` or `caches --by-project` ends the streamed rows there:
    /// stdout holds the header and the n - 1 rows before it, each the row
    /// the collected list writes, and none built from the failed read or
    /// after it; `ndjson` has no `end` line, and the error envelope main
    /// writes next is its last line; the failure is `index_corrupt`. A
    /// format that collects the rows (JSON) writes none of them.
    #[test]
    fn p2_qry_14_a_read_that_fails_mid_stream_ends_the_rows_there() {
        let env = duscope_testkit::TestEnv::new();
        let (root, id) = saved_mixed(&env);
        let dir = env.index_dir();
        for (verb, fields) in &streamed_verbs() {
            let mut line = vec!["duscope"];
            line.extend_from_slice(verb);
            line.extend([root.to_str().unwrap(), "--scan", &id, "--all"]);
            let cli = Cli::try_parse_from(&line).unwrap();
            let shapes: [(Format, Option<&Fields>, bool); 4] = [
                (Format::Ndjson, None, false),
                (Format::Ndjson, Some(fields), false),
                (Format::Plain, None, false),
                (Format::Plain, Some(fields), true),
            ];
            for (format, chosen, header_null) in shapes {
                let (output, capture) = captured(format, chosen, header_null);
                listed(&cli, &dir, &output, false, None).unwrap();
                let whole = capture.take();
                let terminator = if header_null { 0 } else { b'\n' };
                let records: Vec<&[u8]> = whole.split_inclusive(|&b| b == terminator).collect();
                // The lines before the rows (ndjson's header, --header's
                // names) and after them (ndjson's trailer).
                let ndjson = format == Format::Ndjson;
                let before = usize::from(ndjson || header_null);
                let rows = records.len() - before - usize::from(ndjson);
                assert!(rows >= 7, "{line:?} {format:?}: {rows} rows");
                for at in [1, 2, rows / 2, rows] {
                    let shape = format!("{line:?} {format:?} {chosen:?}, row {at} of {rows}");
                    let (output, capture) = captured(format, chosen, header_null);
                    let failure = listed(&cli, &dir, &output, true, Some(at)).unwrap_err();
                    assert_eq!(failure.code, "index_corrupt", "{shape}");
                    let written = capture.take();
                    assert_eq!(
                        String::from_utf8_lossy(&written),
                        String::from_utf8_lossy(&records[..before + at - 1].concat()),
                        "{shape}"
                    );
                    if ndjson {
                        output.failure(&failure);
                        let error = capture.take();
                        let lines: Vec<serde_json::Value> = written
                            .split_inclusive(|&b| b == b'\n')
                            .chain([error.as_slice()])
                            .map(|line| serde_json::from_slice(line).unwrap())
                            .collect();
                        let (last, lines) = lines.split_last().unwrap();
                        assert_eq!(last["error"]["code"], "index_corrupt", "{shape}");
                        assert_eq!(lines[0]["type"], "scan", "{shape}");
                        for row in &lines[1..] {
                            assert_eq!(row["type"], "entry", "{shape}");
                            // A row read whole names its entry, and each
                            // of its examples.
                            assert_ne!(row["name"], "", "{shape}");
                            for example in row["largest"].as_array().into_iter().flatten() {
                                assert_ne!(example["name"], "", "{shape}");
                            }
                        }
                    }
                }
            }
            // JSON holds its rows for the envelope: a failed read writes
            // none, whether the verb would stream them or not.
            for stream in [false, true] {
                let (output, capture) = captured(Format::Json, None, false);
                let failure = listed(&cli, &dir, &output, stream, Some(2)).unwrap_err();
                assert_eq!(failure.code, "index_corrupt", "{line:?} {stream}");
                assert!(capture.take().is_empty(), "{line:?} {stream}");
            }
        }
    }

    #[test]
    fn p1_cli_03_stale_warns_scan_age_past_a_tenth_of_its_window() {
        let window = timegrammar::parse_age("180d").unwrap();
        let now = 2_114_380_800_000_000_000;
        // 18 days is a tenth of 180: older than that warns.
        let old = scan_age(now, now - 19 * 24 * HOUR, window, "180d").unwrap();
        assert_eq!(old.code, "scan_age");
        assert_eq!(
            old.message,
            "the scan is 456 h old, more than a tenth of the 180d window"
        );
        assert!(scan_age(now, now - 17 * 24 * HOUR, window, "180d").is_none());
        // A scan timed on the same clock as the query is never old.
        assert!(scan_age(now, now, window, "180d").is_none());
    }

    #[test]
    fn p5_core_24b_tz_unavailable_names_a_tz_the_system_cannot_read() {
        let named = super::tz_unavailable_warning(Some(OsStr::new("Nowhere/Bogus")));
        assert_eq!(named.code, "tz_unavailable");
        assert_eq!(
            named.message,
            "TZ=\"Nowhere/Bogus\" names no zone the system can read; dates were read as UTC"
        );
        // A typo and a system without the zone read alike: one hint for both.
        assert_eq!(
            named.hint.as_deref(),
            Some(
                "Check the zone's name, install the tzdata package if the system has no \
                 zoneinfo, or give dates in RFC 3339"
            )
        );
        // A control character in it is escaped, not printed.
        let escaped = super::tz_unavailable_warning(Some(OsStr::new("Bad\u{1b}[31m")));
        assert!(
            escaped.message.starts_with("TZ=\"Bad\\u{1b}[31m\" "),
            "{escaped:?}"
        );
        // Unset, or empty (which is UTC, and never fails), the system lacks
        // zoneinfo for its own zone.
        for tz in [None, Some(OsStr::new(""))] {
            let missing = super::tz_unavailable_warning(tz);
            assert_eq!(
                missing.message,
                "the system has no zoneinfo for the local zone; dates were read as UTC"
            );
            assert_eq!(
                missing.hint.as_deref(),
                Some("Install the tzdata package, or give dates in RFC 3339")
            );
        }
    }

    #[test]
    fn p5_core_24b_a_scan_under_an_hour_old_says_its_minutes() {
        let now = 2_114_380_800_000_000_000;
        let (minute, second) = (HOUR / 60, HOUR / 3_600);
        let hour = timegrammar::parse_age("1h").unwrap();
        let young = scan_age(now, now - 17 * minute - 30 * second, hour, "1h").unwrap();
        assert_eq!(
            young.message,
            "the scan is 17 min old, more than a tenth of the 1h window"
        );
        let none = timegrammar::parse_age("0h").unwrap();
        let new = scan_age(now, now - 20 * second, none, "0h").unwrap();
        assert_eq!(
            new.message,
            "the scan is under a minute old, more than a tenth of the 0h window"
        );
        // From an hour on, whole hours, as before: 60 minutes are the first.
        for (minutes, said) in [(59, "59 min"), (60, "1 h"), (61, "1 h")] {
            let old = scan_age(now, now - minutes * minute, hour, "1h").unwrap();
            assert_eq!(
                old.message,
                format!("the scan is {said} old, more than a tenth of the 1h window"),
                "{minutes} minutes"
            );
        }
    }

    fn volume(mount_point: &str, options: &[&str], reason: Option<Skip>) -> VolumeInfo {
        VolumeInfo {
            dev: 1,
            mnt_id: 1,
            mount_point: PathBuf::from(mount_point),
            fs_type: "ext4".to_owned(),
            class: VolumeClass::Local,
            read_only: false,
            case_sensitive: Some(true),
            normalization: Normalization::None,
            options: options.iter().map(|&o| o.to_owned()).collect(),
            atime_updates: None,
            total_bytes: 0,
            free_bytes: 0,
            used_bytes: None,
            space: None,
            reason,
            fsevents: None,
        }
    }

    #[test]
    fn p1_cli_03_atime_unreliable_reads_every_entered_volume() {
        // Over a day, each volume's options deciding (a scan saved before
        // the volumes said how reads move their access times).
        let atime_unreliable = |volumes: &[VolumeInfo]| atime_unreliable(volumes, DAY, Stale);
        let strict = volume("/", &["rw", "strictatime"], None);
        assert!(atime_unreliable(std::slice::from_ref(&strict)).is_none());
        // A second, noatime volume the scan entered warns, though the
        // first is fine.
        let data = volume("/data", &["rw", "noatime"], None);
        let one = atime_unreliable(&[strict.clone(), data.clone()]).unwrap();
        assert_eq!(one.code, "atime_unreliable");
        assert_eq!(one.count, Some(1));
        assert_eq!(
            one.message,
            "/data is mounted noatime, so its access times lag reads"
        );
        assert!(!one.hint.unwrap().contains("strictatime"));
        // A volume the scan did not enter does not count.
        let skipped = volume("/net", &["relatime"], Some(Skip::Network));
        let still_one = atime_unreliable(&[strict, data.clone(), skipped]).unwrap();
        assert_eq!(still_one.count, Some(1));
        let two = atime_unreliable(&[data, volume("/home", &["relatime"], None)]).unwrap();
        assert_eq!(two.count, Some(2));
        // A relatime volume that says so warns only under two days.
        let daily = VolumeInfo {
            atime_updates: Some(AtimeUpdates::Daily),
            ..volume("/home", &["relatime"], None)
        };
        let under = super::atime_unreliable(std::slice::from_ref(&daily), 2 * DAY - 1, Stale);
        assert_eq!(under.unwrap().count, Some(1));
        assert!(super::atime_unreliable(&[daily], 2 * DAY, Stale).is_none());
    }

    #[test]
    fn p5_core_21_atime_unreliable_follows_each_volumes_fact() {
        let with = |at: &str, fact, read_only| VolumeInfo {
            atime_updates: Some(fact),
            read_only,
            ..volume(at, &[], None)
        };
        let message = |volumes: &[VolumeInfo], age, judged| {
            atime_unreliable(volumes, age, judged).map(|w| (w.message, w.count))
        };
        let every = with("/", AtimeUpdates::EveryRead, false);
        let daily = with("/home", AtimeUpdates::Daily, false);
        let first = with("/Users", AtimeUpdates::FirstRead, false);
        let noatime = with("/data", AtimeUpdates::Never, false);
        let read_only = with("/media/cd", AtimeUpdates::Never, true);
        // Every read moves them: never a warning, at any age.
        assert_eq!(message(std::slice::from_ref(&every), 0, Stale), None);
        assert_eq!(message(std::slice::from_ref(&every), 0, Listed), None);
        // At most once a day: only under two days.
        assert_eq!(
            message(std::slice::from_ref(&daily), DAY, Stale),
            Some((
                "/home is mounted relatime, so a read moves its access times at most once a day"
                    .to_owned(),
                Some(1)
            ))
        );
        assert_eq!(message(std::slice::from_ref(&daily), 2 * DAY, Stale), None);
        assert_eq!(
            message(std::slice::from_ref(&daily), 30 * DAY, Listed),
            None
        );
        // The first read after a change: at any age, naming the rule stale
        // kept to, or what a listing shows.
        assert_eq!(
            message(std::slice::from_ref(&first), 30 * DAY, Stale),
            Some((
                "only the first read after a change moves the access times on /Users, so stale \
                 kept a file there only when no read followed its last change"
                    .to_owned(),
                Some(1)
            ))
        );
        assert_eq!(
            message(std::slice::from_ref(&first), 30 * DAY, Listed),
            Some((
                "only the first read after a change moves the access times on /Users, so a file \
                 read again since shows that first read"
                    .to_owned(),
                Some(1)
            ))
        );
        // No read moves them: noatime, or a read-only volume.
        assert_eq!(
            message(std::slice::from_ref(&noatime), 30 * DAY, Stale),
            Some((
                "/data is mounted noatime, so reads never move its access times".to_owned(),
                Some(1)
            ))
        );
        assert_eq!(
            message(std::slice::from_ref(&read_only), 30 * DAY, Listed),
            Some((
                "/media/cd is mounted read-only, so reads never move its access times".to_owned(),
                Some(1)
            ))
        );
        // More than one: counted, and stale says on how many it kept to
        // the narrower rule.
        let all = [every, daily, first, noatime];
        assert_eq!(
            message(&all, DAY, Stale),
            Some((
                "3 volumes the scan entered do not move access times on every read; on 1 of them \
                 stale kept a file only when no read followed its last change"
                    .to_owned(),
                Some(3)
            ))
        );
        assert_eq!(
            message(&all, 2 * DAY, Listed),
            Some((
                "2 volumes the scan entered do not move access times on every read".to_owned(),
                Some(2)
            ))
        );
        let hint = |judged| atime_unreliable(&all, DAY, judged).unwrap().hint.unwrap();
        assert_eq!(
            hint(Stale),
            "Run duscope stale without --atime, which judges files by their modification and \
             change times"
        );
        assert_eq!(
            hint(Listed),
            "Run the query with --time mtime, which judges files by their modification times"
        );
    }
}
