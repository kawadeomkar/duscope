//! `diff`: what changed between two saved scans of one tree: both scans'
//! root, or `--under` a path both hold. Other roots are
//! `incompatible_scans`.

use std::path::{Path, PathBuf};

use duscope_core::envelope::{
    DiffEntry, DiffTotals, Envelope, QueryBlock, SCHEMA_VERSION, Tool, Warning,
};
use duscope_core::index::Index;
use duscope_core::query::diff::{Apart, Cause, LeftOut};
use duscope_core::query::{
    self, DEFAULT_MIN_DELTA, DiffQuery, DiffRows, Page, ScanQuery, ScanSelector, SizeKind, Subtree,
    TreeView, clock,
};
use duscope_core::resolve::resolve_in_index;

use super::next::Hints;
use super::source::{self, LISTED_EXCLUDED, core_failure, read_block, scanned};
use super::{Exit, Failure};
use crate::cli::{self, DiffArgs};
use crate::out::{Format, Output, thousands};

/// `--limit`'s default, and its cap without `-o` or `--all`.
const DEFAULT_LIMIT: usize = 25;
const MAX_LIMIT: usize = 100;

/// `diff`.
pub fn run(args: &DiffArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    written(args, index_dir, output, output.streams())
}

/// `diff`, its rows streamed when `stream` ([`write()`]).
fn written(
    args: &DiffArgs,
    index_dir: Option<&Path>,
    output: &Output,
    stream: bool,
) -> Result<(), Failure> {
    let compared = compare(args, index_dir, output)?;
    let (rows, totals) = compared.rows();
    write(&compared, &rows, totals, output, stream)
}

/// The two saved scans `diff` compares, and what it asks of them.
struct Compared {
    old: Index,
    new: Index,
    /// The entry each scan compares from: the root, or the path both hold.
    bases: (u32, u32),
    /// `--under`, resolved.
    under: Option<PathBuf>,
    /// The index directory the scans were looked for in: none where there
    /// is none, and both are index files --trust names.
    dir: Option<PathBuf>,
    q: DiffQuery,
    /// What each scan did not read that its entries do not say: the
    /// old's, the new's ([`query::diff::left_out`]).
    left_out: (LeftOut, LeftOut),
}

impl Compared {
    /// Each scan from the entry it compares from.
    fn views(&self) -> (Subtree<'_, Index>, Subtree<'_, Index>) {
        (
            Subtree::new(&self.old, self.bases.0),
            Subtree::new(&self.new, self.bases.1),
        )
    }

    /// The changes, with what the two scans do not both hold counted
    /// apart, and the totals.
    fn rows(&self) -> (DiffRows, DiffTotals) {
        let (old_view, new_view) = self.views();
        let left_out = (&self.left_out.0, &self.left_out.1);
        query::diff::diff_rows_apart(&old_view, &new_view, &self.q, left_out)
    }
}

/// The scans `args` names, opened, and the query of them.
fn compare(
    args: &DiffArgs,
    index_dir: Option<&Path>,
    output: &Output,
) -> Result<Compared, Failure> {
    let limit = row_limit(args, output)?;
    // Each side is looked for before either is read: `latest` or an id
    // prefix needs the index directory, and two index files --trust names
    // need none.
    let (old_named, new_named) = (["<OLD>", "old"], ["<NEW>", "new"]);
    let old = selected(&args.old, old_named, index_dir)?;
    let new = selected(&args.new, new_named, index_dir)?;
    // The working directory where `--under` relative, or either scan asked
    // for, reads it.
    let no_path = args.under.is_none();
    let cwd = super::working_dir_for(
        args.under
            .as_deref()
            .into_iter()
            .chain(source::selector_paths(&old.0, &args.trust, no_path))
            .chain(source::selector_paths(&new.0, &args.trust, no_path)),
    )?;
    let under = args
        .under
        .as_deref()
        .map(|path| source::real_path(&cwd, path));
    let old = open(
        &args.old,
        old_named,
        old,
        &cwd,
        under.as_deref(),
        &args.trust,
    )?;
    let new = open(
        &args.new,
        new_named,
        new,
        &cwd,
        under.as_deref(),
        &args.trust,
    )?;
    // The entry each scan compares from: the root, or the path both hold.
    let bases = match &under {
        Some(path) => {
            let (Some(a), Some(b)) = (resolve_in_index(&old, path), resolve_in_index(&new, path))
            else {
                // A read that failed is a damaged index, not a missing path.
                check(&old)?;
                check(&new)?;
                return Err(incompatible(&old, &new, Some(path)));
            };
            (a, b)
        }
        None if old.root_path() == new.root_path() => (0, 0),
        None => return Err(incompatible(&old, &new, None)),
    };
    // Each scan's, once, whatever the walk meets.
    let left_out = (
        query::diff::left_out(&old, bases.0),
        query::diff::left_out(&new, bases.1),
    );
    let size = match args.size {
        Some(cli::SizeKind::Apparent) => SizeKind::Apparent,
        _ => SizeKind::Allocated,
    };
    let q = DiffQuery {
        min_delta: args.min_delta.unwrap_or(DEFAULT_MIN_DELTA),
        depth: args.depth,
        size,
        limit,
    };
    Ok(Compared {
        old,
        new,
        bases,
        under,
        dir: index_dir.map(Path::to_owned),
        q,
        left_out,
    })
}

/// `diff`'s rows, ranked, and built one at a time from the two scans.
trait Changes {
    /// How many rows there are.
    fn len(&self) -> usize;
    /// The row at `at`, counted from 0.
    fn row(&self, old: &dyn TreeView, new: &dyn TreeView, at: usize) -> DiffEntry;
    /// The page with no row built: its count and truncation.
    fn head(&self) -> Page<DiffEntry>;
    /// What the rows leave out, counted apart; nothing, for rows that do
    /// not say.
    fn apart(&self) -> Apart {
        Apart::default()
    }
}

impl Changes for DiffRows {
    fn len(&self) -> usize {
        DiffRows::len(self)
    }

    fn row(&self, old: &dyn TreeView, new: &dyn TreeView, at: usize) -> DiffEntry {
        DiffRows::row(self, old, new, at)
    }

    fn head(&self) -> Page<DiffEntry> {
        Page {
            entries: Vec::new(),
            total_count: self.total_count,
            next: None,
            truncated: self.truncated,
        }
    }

    fn apart(&self) -> Apart {
        self.apart.clone()
    }
}

/// Writes the `rows` of `compared` with their `totals`: after the shared
/// fields under `--json`, and under `--format ndjson` the scans' ids in the
/// first line and the totals in the last. With `stream`, in a format that
/// [`Output::streams`], each row is built as it is written and none is
/// held: both scans are checked before the first row, and after each row
/// is built ([`Index::failed`]); the rows end before the first built from
/// a failed read, and the failure is returned (`ndjson` has no trailer).
/// Otherwise every row is built first, as the envelope's entries (which the
/// hints read), and the scans checked before they are written.
fn write<C: Changes>(
    compared: &Compared,
    rows: &C,
    mut totals: DiffTotals,
    output: &Output,
    stream: bool,
) -> Result<(), Failure> {
    let Compared {
        old,
        new,
        bases,
        under,
        dir,
        q,
        left_out: _,
    } = compared;
    let stream = stream && output.streams();
    let (old_view, new_view) = compared.views();
    totals.old_scan = old.meta().scan_id.to_string();
    totals.new_scan = new.meta().scan_id.to_string();
    let path = new_view.root_path().to_string_lossy().into_owned();
    let mut page = rows.head();
    if !stream {
        page.entries = (0..rows.len())
            .map(|at| rows.row(&old_view, &new_view, at))
            .collect();
    }
    let mut filters = vec![format!("--min-delta={}", q.min_delta)];
    if let Some(path) = under {
        filters.push(format!("--under={}", path.display()));
    }
    let returned_count = if stream {
        rows.len()
    } else {
        page.entries.len()
    } as u64;
    let block = read_block(new, &[bases.1], q.size, Some(LISTED_EXCLUDED));
    let sources = (old.meta().source.as_str(), new.meta().source.as_str());
    let warnings = source::excluded_truncated(&block, Some(&path))
        .into_iter()
        .chain(compared_in_part(&rows.apart(), sources))
        .collect();
    // Without an index directory, nothing to tell the ids apart from.
    let short = |id: &str| match dir {
        Some(dir) => query::short_id(dir, id),
        None => query::shortest_prefix(id, &[]).to_owned(),
    };
    let ids = (short(&totals.old_scan), short(&totals.new_scan));
    let footer = footer(&totals, &ids, output);
    let mut envelope = Envelope {
        ok: true,
        schema_version: SCHEMA_VERSION,
        tool: Tool::CURRENT,
        scan: block,
        query: QueryBlock {
            command: "diff",
            path,
            depth: q.depth,
            limit: q.limit.map(|l| l as u64),
            sort: "abs_delta_desc".to_owned(),
            filters,
        },
        entries: page.entries,
        returned_count,
        total_count: page.total_count,
        truncated: page.truncated,
        next_cursor: None,
        warnings,
        next: Vec::new(),
    };
    envelope.next = next(&envelope, new.file());
    check(old)?;
    check(new)?;
    if !stream {
        return output.list_diff(&envelope, &totals, &footer);
    }
    let built = (0..rows.len())
        .map(|at| rows.row(&old_view, &new_view, at))
        .take_while(|_| !old.failed() && !new.failed());
    output.list_rows_diff(
        &envelope,
        built,
        &totals,
        || {
            check(old)?;
            check(new)
        },
        &footer,
    )
}

/// The rows to return: `--limit`, else the configuration file's `limit`,
/// else 25, and 100 at most unless `-o` names a file; every row with
/// `--all` or `ndjson`, which has no default limit for the file's to stand
/// in for. A limit past 100 is refused naming the flag or the file's line.
fn row_limit(args: &DiffArgs, output: &Output) -> Result<Option<usize>, Failure> {
    if output.format == Format::Ndjson || args.all {
        return Ok(None);
    }
    let too_many = |asked: usize| asked > MAX_LIMIT && output.file.is_none();
    let more = |asked: usize| format!("{asked} is more than the {MAX_LIMIT} rows a list returns");
    match (args.limit, args.configured_limit.as_ref()) {
        (Some(asked), _) if too_many(asked) => Err(Failure::new(
            Exit::Usage,
            "usage",
            format!("--limit {}", more(asked)),
        )
        .hint("Rerun duscope with --format ndjson or --all to stream every row, or -o FILE")),
        (Some(asked), _) => Ok(Some(asked)),
        (None, Some(set)) if too_many(set.value) => Err(set.refused(&more(set.value))),
        (None, Some(set)) => Ok(Some(set.value)),
        (None, None) => Ok(Some(DEFAULT_LIMIT)),
    }
}

/// The selector `text`, the argument `argument` names (on the command
/// line, then in a tool call), and the index directory it is looked for in
/// ([`source::looked_in`]).
fn selected<'a>(
    text: &str,
    [argument, tool_argument]: [&str; 2],
    index_dir: Option<&'a Path>,
) -> Result<(ScanSelector, &'a Path), Failure> {
    let selector = super::source::selector(text, argument, tool_argument)?;
    let dir = source::looked_in(&selector, index_dir)?;
    Ok((selector, dir))
}

/// The saved scan `selector` names, `text` as given, the argument
/// `argument` names (on the command line, then in a tool call), in `dir`.
/// `under` picks `latest`; whether a named scan holds it is the
/// comparison's to say (`incompatible_scans`), not the lookup's.
fn open(
    text: &str,
    [argument, tool_argument]: [&str; 2],
    (selector, dir): (ScanSelector, &Path),
    cwd: &Path,
    under: Option<&Path>,
    trust: &[PathBuf],
) -> Result<Index, Failure> {
    let path = match selector {
        ScanSelector::Latest => under,
        _ => None,
    };
    let q = ScanQuery {
        index_dir: dir,
        path,
        cwd,
        // Old scans are what diff compares: none is stale to it.
        max_age_ns: i64::MAX,
        now: clock::now(),
        trust,
    };
    let resolved = source::resolve_saved(&selector, &q, scanned)
        .map_err(source::resolve_failure(argument, tool_argument))?
        .ok_or_else(|| {
            Failure::new(
                Exit::NotFound,
                "scan_not_found",
                format!("no saved scan answers {text}"),
            )
            .hint("Run duscope scans to list the saved scans")
        })?;
    Ok(resolved.index)
}

/// `diff`'s hints, on the new scan: the largest change still in it, and
/// the largest entries under the path.
fn next(e: &Envelope<DiffEntry>, file: &Path) -> Vec<String> {
    let Some(mut hints) = Hints::new(e.scan.id.as_deref(), Some(file)) else {
        return Vec::new();
    };
    let changed = e
        .entries
        .iter()
        .find(|row| row.change != "removed")
        .map(|row| row.path.as_str());
    hints
        .run("explain", changed, &[])
        .run("top", Some(&e.query.path), &[])
        .done()
}

/// `index_corrupt` when a read of `index` failed after it opened.
fn check(index: &Index) -> Result<(), Failure> {
    match index.failure() {
        Some(message) => Err(core_failure(duscope_core::CoreError::IndexCorrupt {
            file: index.file().display().to_string(),
            message,
            budget_cut: index.budget_cut(),
        })),
        None => Ok(()),
    }
}

/// `incompatible_scans`: two roots, and no `--under` path both hold.
fn incompatible(old: &Index, new: &Index, under: Option<&Path>) -> Failure {
    let message = match under {
        Some(path) => format!(
            "the scans do not both hold {}: {} is a scan of {}, {} of {}",
            path.display(),
            old.meta().scan_id,
            old.root_path().display(),
            new.meta().scan_id,
            new.root_path().display()
        ),
        None => format!(
            "the scans have different roots: {} is a scan of {}, {} of {}",
            old.meta().scan_id,
            old.root_path().display(),
            new.meta().scan_id,
            new.root_path().display()
        ),
    };
    Failure::new(Exit::Usage, "incompatible_scans", message)
        .hint("Rerun duscope diff with --under naming a path both scans hold")
}

/// `compared_in_part`, when the walk counted apart what the two scans do
/// not both hold ([`Apart`]): each cause, with the scan whose it is and how
/// many entries, then the bytes counted apart in each scan. `sources` are
/// the scans' `scan_meta.source`, the old's and the new's, which name the
/// format of an import's file.
fn compared_in_part(apart: &Apart, sources: (&str, &str)) -> Option<Warning> {
    if apart.is_empty() {
        return None;
    }
    let mut causes = Vec::new();
    let mut imported = false;
    let mut scanned = false;
    for (in_old, cause, n) in apart.causes() {
        let (side, other) = if in_old {
            ("old", "new")
        } else {
            ("new", "old")
        };
        // The file the scan that left it out was imported from.
        let file = match (if in_old { sources.0 } else { sources.1 }).strip_prefix("import:") {
            Some("gpscan") => ".gpscan".to_owned(),
            Some(format) => format.to_owned(),
            None => "imported".to_owned(),
        };
        let dirs = || counted(n, "directory", "directories");
        let text = match cause {
            Cause::Excluded => format!("{} an exclude pattern kept the {side} scan out of", dirs()),
            Cause::ExcludedCache => format!("{} a cache rule kept the {side} scan out of", dirs()),
            Cause::SkippedContainers => {
                format!("{} --skip-containers kept the {side} scan out of", dirs())
            }
            Cause::NotEntered => format!(
                "{} the {side} scan did not enter",
                counted(n, "mounted filesystem", "mounted filesystems")
            ),
            Cause::Automount => format!(
                "{} the {side} scan did not mount",
                counted(n, "automount point", "automount points")
            ),
            Cause::Unreadable => format!("{} the {side} scan could not read", dirs()),
            Cause::NotHeld => format!(
                "{} of the {other} scan that the {side} scan's {file} file cannot hold (no bytes, \
                 or a later hard link)",
                counted(n, "entry", "entries")
            ),
            Cause::OwnBytes => format!(
                "the bytes {} of the {other} scan take themselves, which the {side} scan's {file} \
                 file does not hold",
                dirs()
            ),
        };
        if matches!(cause, Cause::NotHeld | Cause::OwnBytes) {
            imported = true;
        } else {
            scanned = true;
        }
        causes.push(text);
    }
    let several = causes.len() > 1;
    if let Some(last) = causes.last_mut().filter(|_| several) {
        last.insert_str(0, "and ");
    }
    let hint = match (scanned, imported) {
        (true, false) => {
            "Compare two scans saved with the same options and by the same user (duscope scan \
             --save)"
        }
        (false, _) => "Compare two scans saved with duscope scan --save, rather than an import",
        (true, true) => {
            "Compare two scans saved with the same options and by the same user (duscope scan \
             --save), rather than an import"
        }
    };
    Some(Warning {
        code: "compared_in_part",
        message: format!(
            "the totals leave out what the two scans do not both hold: {}; {} bytes of the old \
             scan and {} of the new are counted apart",
            causes.join(", "),
            thousands(apart.old_bytes),
            thousands(apart.new_bytes)
        ),
        count: Some(apart.count()),
        hint: Some(hint.to_owned()),
    })
}

/// `n` and what it counts, one or more.
fn counted(n: u64, one: &str, more: &str) -> String {
    format!("{} {}", thousands(n), if n == 1 { one } else { more })
}

/// The one line for people: bytes come and gone, the net, the entries,
/// and the two scans by their shortest ids.
fn footer(t: &DiffTotals, (old_id, new_id): &(String, String), output: &Output) -> String {
    let size = |n: u64| output.units.size(n);
    let net = if t.net_bytes < 0 {
        format!("-{}", size(t.net_bytes.unsigned_abs()))
    } else {
        format!("+{}", size(t.net_bytes.unsigned_abs()))
    };
    format!(
        "+{} added · -{} removed · net {net} · {} entries added, {} removed, {} changed · {old_id} → {new_id}",
        size(t.added_bytes),
        size(t.removed_bytes),
        thousands(t.added_count),
        thousands(t.removed_count),
        thousands(t.changed_count),
    )
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use clap::Parser;
    use duscope_core::envelope::DiffEntry;
    use duscope_core::query::{self, Page, TreeView};

    use super::{Changes, compare, write, written};
    use crate::cli::{Cli, Verb};
    use crate::out::{Capture, Fields, Format, Output, Units};
    use crate::verbs::Failure;

    /// `tree` scanned, changed (files removed, added, grown and shrunk, a
    /// directory removed, a file become a directory) and scanned again,
    /// each scan saved in `env`'s index directory: the root and the two
    /// scans' ids.
    fn saved_pair(env: &duscope_testkit::TestEnv) -> (PathBuf, String, String) {
        let root = env.work_dir().canonicalize().unwrap().join("tree");
        let dirs = ["a", "a/deep", "b", "gone", "gone/inner"];
        for dir in dirs {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let file = |i: usize| root.join(dirs[i % 3]).join(format!("{i:02}.bin"));
        for i in 0..40usize {
            std::fs::write(file(i), vec![b'x'; (i * 997) % 20_000 + 1]).unwrap();
        }
        std::fs::write(root.join("gone/inner/x"), vec![b'x'; 9000]).unwrap();
        std::fs::write(root.join("b/becomes"), b"a file").unwrap();
        let save = || {
            let mut argv: Vec<std::ffi::OsString> = ["duscope", "scan", "--save", "--json"]
                .into_iter()
                .map(Into::into)
                .collect();
            argv.extend([root.clone().into(), "--index-dir".into()]);
            argv.extend([env.index_dir().into(), "--config".into(), "none".into()]);
            let (code, written) = crate::run_captured(argv);
            assert_eq!(code, 0, "{}", String::from_utf8_lossy(&written));
            let envelope: serde_json::Value = serde_json::from_slice(&written).unwrap();
            envelope["scan"]["id"].as_str().unwrap().to_owned()
        };
        let old = save();
        for i in 0..8 {
            std::fs::remove_file(file(i)).unwrap();
        }
        for i in 10..30usize {
            let size = if i % 2 == 0 { (i + 2) * 8192 } else { 1 };
            std::fs::write(file(i), vec![b'x'; size]).unwrap();
        }
        for i in 40..52usize {
            std::fs::write(file(i), vec![b'x'; i * 1000]).unwrap();
        }
        std::fs::remove_dir_all(root.join("gone")).unwrap();
        std::fs::remove_file(root.join("b/becomes")).unwrap();
        std::fs::create_dir(root.join("b/becomes")).unwrap();
        let new = save();
        (root, old, new)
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

    fn fields() -> Fields {
        Fields::Named(
            ["name", "change", "delta_bytes"]
                .map(str::to_owned)
                .to_vec(),
        )
    }

    /// `diff` written collected and streamed to the same output gives the
    /// same bytes: `ndjson` (every row, the trailer's counts), with
    /// `--fields` and `--detail`, and `--plain` with `--all`, with
    /// `--fields`, `--header` and `-0`, and with a limit.
    #[test]
    fn p2_qry_14_diff_streamed_rows_are_the_collected_rows_byte_for_byte() {
        let env = duscope_testkit::TestEnv::new();
        let (_, old, new) = saved_pair(&env);
        let dir = env.index_dir();
        let fields = fields();
        let shapes: [(Format, Option<&Fields>, bool, &[&str]); 6] = [
            (Format::Ndjson, None, false, &[]),
            (Format::Ndjson, Some(&fields), false, &[]),
            (Format::Ndjson, Some(&Fields::Detail), false, &[]),
            (Format::Plain, None, false, &["--all"]),
            (Format::Plain, Some(&fields), true, &["--all"]),
            (Format::Plain, None, false, &["--limit", "3"]),
        ];
        for (format, chosen, header_null, extra) in shapes {
            let mut line = vec!["duscope", "diff", &old, &new, "--min-delta", "1"];
            line.extend_from_slice(extra);
            let cli = Cli::try_parse_from(&line).unwrap();
            let Some(Verb::Diff(args)) = &cli.verb else {
                unreachable!()
            };
            let written = |stream: bool| {
                let (output, capture) = captured(format, chosen, header_null);
                written(args, Some(&dir), &output, stream).unwrap();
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

    /// `rows`, with a read of the old scan (`old`) or of the new one
    /// failing before the row at `at` (counted from 1) is built: the read
    /// of the id past that scan's last entry, which the index fails as it
    /// fails a read of a file overwritten under it; from then on each of
    /// that scan's entries reads as empty.
    struct FailAt<'r, C> {
        rows: &'r C,
        at: usize,
        old: bool,
    }

    impl<C: Changes> Changes for FailAt<'_, C> {
        fn len(&self) -> usize {
            self.rows.len()
        }

        fn row(&self, old: &dyn TreeView, new: &dyn TreeView, at: usize) -> DiffEntry {
            if at + 1 == self.at {
                let failing = if self.old { old } else { new };
                failing.node(failing.len());
            }
            self.rows.row(old, new, at)
        }

        fn head(&self) -> Page<DiffEntry> {
            self.rows.head()
        }
    }

    /// `diff` as `cli` asks, on the saved scans in `dir`, written to
    /// `output` as the verb writes it, streamed when `stream`; with
    /// `fail`, a read of the old scan (`true`) or the new one fails at
    /// that row ([`FailAt`]).
    fn diffed(
        cli: &Cli,
        dir: &Path,
        output: &Output,
        stream: bool,
        fail: Option<(usize, bool)>,
    ) -> Result<(), Failure> {
        let Some(Verb::Diff(args)) = &cli.verb else {
            unreachable!()
        };
        let compared = compare(args, Some(dir), output)?;
        let (old, new) = compared.views();
        let (rows, totals) = query::diff_rows(&old, &new, &compared.q);
        drop((old, new));
        match fail {
            Some((at, old)) => {
                let failing = FailAt {
                    rows: &rows,
                    at,
                    old,
                };
                write(&compared, &failing, totals, output, stream)
            }
            None => write(&compared, &rows, totals, output, stream),
        }
    }

    /// A read of either scan that fails at row n of `diff` ends the
    /// streamed rows there: stdout holds the header and the n - 1 rows
    /// before it, each the row the collected list writes, and none built
    /// from the failed read or after it; `ndjson` has no `end` line, and
    /// the error envelope main writes next is its last line; the failure
    /// is `index_corrupt`. A format that collects the rows (JSON) writes
    /// none of them.
    #[test]
    fn p2_qry_14_a_read_that_fails_mid_stream_ends_the_diff_rows_there() {
        let env = duscope_testkit::TestEnv::new();
        let (_, old, new) = saved_pair(&env);
        let dir = env.index_dir();
        let line = ["duscope", "diff", &old, &new, "--min-delta", "1", "--all"];
        let cli = Cli::try_parse_from(line).unwrap();
        let fields = fields();
        let shapes: [(Format, Option<&Fields>, bool); 4] = [
            (Format::Ndjson, None, false),
            (Format::Ndjson, Some(&fields), false),
            (Format::Plain, None, false),
            (Format::Plain, Some(&fields), true),
        ];
        for (format, chosen, header_null) in shapes {
            let (output, capture) = captured(format, chosen, header_null);
            diffed(&cli, &dir, &output, false, None).unwrap();
            let whole = capture.take();
            let terminator = if header_null { 0 } else { b'\n' };
            let records: Vec<&[u8]> = whole.split_inclusive(|&b| b == terminator).collect();
            // The lines before the rows (ndjson's header, --header's
            // names) and after them (ndjson's trailer).
            let ndjson = format == Format::Ndjson;
            let before = usize::from(ndjson || header_null);
            let rows = records.len() - before - usize::from(ndjson);
            assert!(rows >= 30, "{format:?}: {rows} rows");
            for (at, old) in [1, 2, rows / 2, rows]
                .into_iter()
                .flat_map(|at| [(at, true), (at, false)])
            {
                let side = if old { "old" } else { "new" };
                let shape = format!("{format:?} {chosen:?}, the {side} scan at row {at} of {rows}");
                let (output, capture) = captured(format, chosen, header_null);
                let failure = diffed(&cli, &dir, &output, true, Some((at, old))).unwrap_err();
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
        // JSON holds its rows for the envelope: a failed read writes none,
        // whether the verb would stream them or not.
        for stream in [false, true] {
            let (output, capture) = captured(Format::Json, None, false);
            let failure = diffed(&cli, &dir, &output, stream, Some((2, false))).unwrap_err();
            assert_eq!(failure.code, "index_corrupt", "{stream}");
            assert!(capture.take().is_empty(), "{stream}");
        }
    }
}
