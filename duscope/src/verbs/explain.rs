//! `explain`: facts about one path, from the newest saved scan that holds
//! it (or `--scan`), else from a fresh `stat`; and with `--errors`, what a
//! saved scan could not read.

use std::ffi::OsString;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use duscope_core::CoreError;
use duscope_core::envelope::{
    Envelope, Explain, ObjectEnvelope, ObjectQuery, QueryBlock, SCHEMA_VERSION, ScanBlock,
    ScanErrorEntry, Tool, Warning, path_fields,
};
use duscope_core::handle::{Handle, HandlePayload, Key, LIFETIME_NS};
use duscope_core::index::Index;
use duscope_core::query::{
    ExplainQuery, Node, ScanSelector, SizeKind, TreeView as _, abs_path, clock, explain,
    explain_stat, explain_unindexed, shared_extents,
};
use duscope_core::resolve::resolve_path;
use duscope_walk::{EntryStat, Kind};

use super::next::Hints;
use super::source::{
    LISTED_EXCLUDED, Lookup, core_failure, excluded_truncated, live_stat, missing_path, read_block,
    stale_index,
};
use super::{Exit, Failure, scan};
use crate::cli::ExplainArgs;
use crate::out::{Output, thousands};

/// `explain`.
pub fn run(args: &ExplainArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    let lookup = Lookup::new(
        args.max_age.as_deref(),
        args.test_now.as_deref(),
        &args.trust,
        index_dir,
    )?;
    if let Some(selector) = &args.errors {
        return errors_named(selector, &lookup, output);
    }
    let given = args.path.as_deref().unwrap_or(Path::new("."));
    let path = unresolved_last(&super::working_dir_for([given])?, given);
    let selector = match &args.scan {
        Some(text) => lookup.named(super::source::selector(text, "--scan", "scan_id")?)?,
        None => ScanSelector::Latest,
    };
    let caches = scan::cache_rules_at(
        args.caches_extra.as_deref(),
        args.caches_extra_at.as_deref(),
    )?;
    let env = |name: &str| std::env::var_os(name);
    let q = ExplainQuery {
        caches: &caches,
        env: &env,
    };
    // For an MCP tool call, the entry at the bound path read now through
    // descriptors: every fact and the handle are of the object at the path
    // itself, never one a link put on the way leads to (P5-SEC-07).
    let live = if super::mcp::bound_roots().is_some() {
        Live::Bound(live_stat(&path)?)
    } else {
        Live::ByPath
    };
    super::source::between_reads();
    let resolved = lookup.resolve(&selector, ["--scan", "scan_id"], Some(&path))?;
    let (scan, file, mut result, warnings, row) = if let Some(r) = resolved {
        let mut facts = explain(&r.index, r.base, &q).map_err(core_failure)?;
        if args.extents {
            shared_extents(Some(&r.index), r.base, &path, &mut facts).map_err(core_failure)?;
        }
        let warnings = r
            .stale
            .then(|| stale_index(&r.index, &lookup.max_age))
            .into_iter()
            .chain(clones_named(&crate::command_line()))
            .collect();
        let size = if r.index.meta().size_kind == "apparent" {
            SizeKind::Apparent
        } else {
            SizeKind::Allocated
        };
        let file = r.index.file().to_owned();
        // Every excluded directory under the path: an answer of one object
        // lists them all.
        let block = read_block(&r.index, &[r.base], size, None);
        let row = r.index.node(r.base);
        readable(&r.index)?;
        (Some(block), Some(file), facts, warnings, Some(row))
    } else {
        let mut facts = live.unindexed(&path, &q)?;
        if args.extents {
            shared_extents(None, 0, &path, &mut facts).map_err(core_failure)?;
        }
        let warnings = clones_named(&crate::command_line()).into_iter().collect();
        (None, None, facts, warnings, None)
    };
    let found = live.found(&path)?;
    result.handle = handle(
        output,
        lookup.dir.as_deref(),
        &path,
        found.as_ref(),
        &result,
        scan.as_ref(),
        row.as_ref(),
    );
    let path = path.to_string_lossy().into_owned();
    let next = next(scan.as_ref(), file.as_deref(), &path, result.kind);
    let envelope = ObjectEnvelope {
        ok: true,
        schema_version: SCHEMA_VERSION,
        tool: Tool::CURRENT,
        scan,
        query: ObjectQuery {
            command: "explain",
            path,
        },
        result,
        warnings,
        next,
    };
    let lines = people(&envelope.result, output);
    output.object(&envelope, &plain(&envelope.result), &lines)
}

/// `deprecated_flag` where the command line `ran` names `--extents` by its
/// former name, `--clones`, which works until the next minor release
/// removes it. explain has no other `--clones`, and no flag of its takes a
/// value that starts with a dash, so the word before any `--` is the flag.
fn clones_named(ran: &[OsString]) -> Option<Warning> {
    ran.iter()
        .skip(1)
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--clones")
        .then(|| Warning {
            code: "deprecated_flag",
            message: "explain --clones is deprecated, and the next minor release removes it: \
                      --extents is its name"
                .to_owned(),
            count: None,
            hint: Some("Run duscope explain with --extents in place of --clones".to_owned()),
        })
}

/// How `explain` reads the entry at its path.
enum Live {
    /// By path, as from a shell.
    ByPath,
    /// For an MCP tool call, through descriptors before the facts: the
    /// entry, or `None` where nothing is there.
    Bound(Option<EntryStat>),
}

impl Live {
    /// The facts of `path`, which no saved scan holds: from the entry read
    /// through descriptors, for an MCP tool call, else from a fresh `lstat`.
    fn unindexed(&self, path: &Path, q: &ExplainQuery<'_>) -> Result<Explain, Failure> {
        match self {
            Live::Bound(Some(stat)) => Ok(explain_stat(path, stat, q)),
            Live::Bound(None) => Err(missing_path(path)),
            Live::ByPath => explain_unindexed(path, q).map_err(|e| match e {
                // Nothing at the path: the answer every verb gives.
                CoreError::ScanNotFound(_) => missing_path(path),
                other => core_failure(other),
            }),
        }
    }

    /// The entry at `path` a handle is issued for: for an MCP tool call,
    /// the one read through descriptors before the facts, once a second read
    /// finds the same object there (else the facts may mix what was there
    /// with what is now, and the call fails `path_changed`); else an `lstat`
    /// now.
    fn found(&self, path: &Path) -> Result<Option<EntryStat>, Failure> {
        match self {
            Live::Bound(found) => {
                let now = live_stat(path)?;
                if now.map(|stat| stat.ident()) != found.map(|stat| stat.ident()) {
                    return Err(changed(path));
                }
                Ok(*found)
            }
            Live::ByPath => Ok(std::fs::symlink_metadata(path)
                .ok()
                .map(|meta| EntryStat::from_metadata(&meta))),
        }
    }
}

/// `path_changed`: the object at `path` changed while `explain` read it.
fn changed(path: &Path) -> Failure {
    Failure::new(
        Exit::Runtime,
        "path_changed",
        format!("{} changed while it was read", path.display()),
    )
    .hint("Run the same command again")
}

/// A handle for `path` as `explain` found it, for `--json` alone, which
/// prints it: its device and inode now (`found`, read without following a
/// final link: the path itself, not what a link leads to; for an MCP tool
/// call, through descriptors), its bytes on disk in `result`, the scan, fifteen
/// minutes from now by the clock; signed with the key in the index
/// directory `dir`. A saved scan's facts are signed only for the entry its
/// `row` records ([`differs`]). None where the path is gone or changed since
/// the scan, or the key cannot be read or made, which a warning in the log
/// says.
fn handle(
    output: &Output,
    dir: Option<&Path>,
    path: &Path,
    found: Option<&EntryStat>,
    result: &Explain,
    scan: Option<&ScanBlock>,
    row: Option<&Node>,
) -> Option<String> {
    if !output.is_json() {
        return None;
    }
    let dir = dir?;
    let found = found?;
    let kind = match found.kind {
        Kind::Dir => "dir",
        Kind::File => "file",
        Kind::Symlink => "symlink",
        _ => "other",
    };
    if row.is_some_and(|row| kind != result.kind || (kind != "dir" && differs(found, row))) {
        log::warn!("no handle: {} has changed since the scan", path.display());
        return None;
    }
    let key = match Key::open(dir) {
        Ok(key) => key,
        Err(e) => {
            log::warn!("no handle: {e}");
            return None;
        }
    };
    let payload = HandlePayload {
        path: path.as_os_str().as_bytes().to_vec(),
        dev: found.dev,
        ino: found.ino,
        allocated: result.allocated_bytes,
        scan_id: scan.and_then(|s| s.id.clone()).unwrap_or_default(),
        // The clock, not --test-now: a handle holds fifteen minutes.
        expires_at: clock::now().saturating_add(LIFETIME_NS),
    };
    Some(Handle::issue(&key, &payload))
}

/// Whether a non-directory `found` at the path now is not the entry a saved
/// scan's `row` records, at the precision the scan kept: another
/// modification time to the nanosecond, or another change time where the
/// scan recorded one, which moves with a new file, a mode, owner or link
/// count changed, and which `cp -p` or `rsync -a` cannot set back. An
/// import keeps whole seconds and no change time: the modification time's
/// second is compared.
fn differs(found: &EntryStat, row: &Node) -> bool {
    const SECOND: i64 = 1_000_000_000;
    match row.ctime() {
        Some(ctime) => found.mtime_ns != row.mtime_ns || found.ctime_ns != ctime,
        None => found.mtime_ns.div_euclid(SECOND) != row.mtime_ns.div_euclid(SECOND),
    }
}

/// `explain`'s hints: what the scan could not read, when it could not
/// read something, and a directory's largest entries and caches.
fn next(scan: Option<&ScanBlock>, file: Option<&Path>, path: &str, kind: &str) -> Vec<String> {
    let Some(mut hints) = Hints::new(scan.and_then(|s| s.id.as_deref()), file) else {
        return Vec::new();
    };
    if scan.is_some_and(|s| s.error_count > 0) {
        hints.errors();
    }
    if kind == "dir" {
        hints
            .run("top", Some(path), &[])
            .run("caches", Some(path), &[]);
    }
    hints.done()
}

/// `given`, absolute, with every symbolic link above its last component
/// resolved and the last one kept: `explain` speaks of a link, not of what
/// it leads to.
///
/// For an MCP tool call, `given` as the server bound it, which is not
/// resolved again ([`super::source::real_path`]).
pub(super) fn unresolved_last(cwd: &Path, given: &Path) -> PathBuf {
    if super::mcp::bound_roots().is_some() {
        return cwd.join(given);
    }
    let absolute: PathBuf = cwd.join(given).components().collect();
    match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) => resolve_path(cwd, parent).real.join(name),
        _ => resolve_path(cwd, given).real,
    }
}

/// The facts for people: one line each, name and value.
fn people(e: &Explain, output: &Output) -> Vec<(String, String)> {
    let size = |n: u64| output.units.size(n);
    let mut lines = vec![
        ("path".to_owned(), e.path.clone()),
        ("kind".to_owned(), e.kind.to_owned()),
        (
            "size".to_owned(),
            format!(
                "{} allocated · {} apparent",
                size(e.allocated_bytes),
                size(e.apparent_bytes)
            ),
        ),
    ];
    if let (Some(files), Some(dirs)) = (e.file_count, e.dir_count) {
        lines.push((
            "contents".to_owned(),
            format!("{} files · {} dirs", thousands(files), thousands(dirs)),
        ));
    }
    lines.push(("modified".to_owned(), e.mtime.clone()));
    if let Some(nlink) = e.nlink {
        lines.push(("links".to_owned(), thousands(nlink)));
    }
    if let Some(outside) = e.links_outside_subtree {
        lines.push(("links outside".to_owned(), thousands(outside)));
    }
    if e.is_clone == Some(true) || e.clone_members_outside.is_some_and(|n| n > 0) {
        // An extent map (`--extents` on btrfs, XFS) says that extents are
        // shared, not with whom.
        let clones = match (e.clone_group_size, e.clone_members_outside) {
            (None, None) => "shares extents with other files or snapshots".to_owned(),
            (size, outside) => format!(
                "group of {} · {} outside",
                size.map_or("-".to_owned(), thousands),
                outside.map_or("-".to_owned(), thousands)
            ),
        };
        lines.push(("clones".to_owned(), clones));
    }
    if let (Some(bytes), Some(kind)) = (e.freeable_now_bytes, e.freeable_kind) {
        lines.push((
            "freeable now".to_owned(),
            format!("{} ({})", size(bytes), kind.replace('_', " ")),
        ));
    }
    if let Some(by) = e.regenerable_by {
        lines.push(("regenerable by".to_owned(), by.to_owned()));
    }
    if e.cachedir_tag {
        lines.push(("CACHEDIR.TAG".to_owned(), "valid".to_owned()));
    }
    if let Some(git) = &e.git {
        let mut state = vec![if git.ignored {
            "ignored"
        } else {
            "not ignored"
        }];
        if git.precious {
            state.push("precious");
        }
        state.push(if git.tracked_inside {
            "tracked files inside"
        } else {
            "nothing tracked inside"
        });
        lines.push((
            "git".to_owned(),
            format!("{} · in {}", state.join(" · "), git.repo_root),
        ));
    }
    if !e.flags.is_empty() {
        lines.push(("flags".to_owned(), e.flags.join(" ")));
    }
    lines.push(("confidence".to_owned(), e.confidence.to_owned()));
    for line in &e.evidence {
        lines.push(("evidence".to_owned(), line.clone()));
    }
    lines
}

/// The facts for `--plain`: name and value, raw bytes for the path.
fn plain(e: &Explain) -> Vec<(&'static str, Vec<u8>)> {
    let opt = |v: Option<u64>| v.map_or_else(Vec::new, |n| n.to_string().into_bytes());
    vec![
        ("path", e.path_bytes.clone()),
        ("kind", e.kind.as_bytes().to_vec()),
        (
            "allocated_bytes",
            e.allocated_bytes.to_string().into_bytes(),
        ),
        ("apparent_bytes", e.apparent_bytes.to_string().into_bytes()),
        ("nlink", opt(e.nlink)),
        ("links_outside_subtree", opt(e.links_outside_subtree)),
        ("freeable_now_bytes", opt(e.freeable_now_bytes)),
        (
            "freeable_kind",
            e.freeable_kind.unwrap_or_default().as_bytes().to_vec(),
        ),
        (
            "regenerable_by",
            e.regenerable_by.unwrap_or_default().as_bytes().to_vec(),
        ),
        ("confidence", e.confidence.as_bytes().to_vec()),
    ]
}

/// Fails `index_corrupt` where a read of `index` failed: every entry read
/// after it is empty. Asked after the last read an answer is made from.
fn readable(index: &Index) -> Result<(), Failure> {
    let Some(message) = index.failure() else {
        return Ok(());
    };
    Err(core_failure(CoreError::IndexCorrupt {
        file: index.file().display().to_string(),
        message,
        budget_cut: index.budget_cut(),
    }))
}

/// `--errors SELECTOR`: [`errors`] of the saved scan `text` names, `latest`
/// the one of the working directory.
fn errors_named(text: &str, lookup: &Lookup, output: &Output) -> Result<(), Failure> {
    if output.fields_first::<ScanErrorEntry>("explain --errors")? {
        return Ok(());
    }
    let selector = lookup.named(super::source::selector(text, "--errors", "errors")?)?;
    let Some(resolved) = lookup.resolve(&selector, ["--errors", "errors"], None)? else {
        return Err(Failure::new(
            Exit::NotFound,
            "scan_not_found",
            format!("no saved scan holds {}", super::working_dir()?.display()),
        )
        .hint("Run duscope scans to list the saved scans"));
    };
    errors(&resolved.index, output)
}

/// `--errors`: the directories a saved scan listed but could not read, and
/// the entries it listed but could not examine, path bytewise.
fn errors(index: &Index, output: &Output) -> Result<(), Failure> {
    let rows = index.scan_errors().map_err(core_failure)?;
    let mut entries: Vec<ScanErrorEntry> = rows
        .into_iter()
        .map(|(id, name, errno)| {
            let mut path = abs_path(index, id);
            let kind = match name {
                Some(name) => {
                    if path.last() != Some(&b'/') {
                        path.push(b'/');
                    }
                    path.extend_from_slice(&name);
                    "entry"
                }
                None => "directory",
            };
            let (text, path_raw) = path_fields(&path);
            ScanErrorEntry {
                path: text,
                path_bytes: path,
                kind,
                errno,
                message: std::io::Error::from_raw_os_error(errno).to_string(),
                path_raw,
            }
        })
        .collect();
    entries.sort_by(|a, b| a.path_bytes.cmp(&b.path_bytes));
    let block = read_block(index, &[0], SizeKind::Allocated, Some(LISTED_EXCLUDED));
    // A path built from rows the reader refused names no entry.
    readable(index)?;
    let warnings = excluded_truncated(&block, Some(&block.root))
        .into_iter()
        .collect();
    let count = entries.len() as u64;
    let footer = format!(
        "{} unreadable · saved scan {}",
        thousands(count),
        index.meta().scan_id
    );
    let envelope = Envelope {
        ok: true,
        schema_version: SCHEMA_VERSION,
        tool: Tool::CURRENT,
        query: QueryBlock {
            command: "explain --errors",
            path: block.root.clone(),
            depth: None,
            limit: None,
            sort: "path".to_owned(),
            filters: Vec::new(),
        },
        scan: block,
        entries,
        returned_count: count,
        total_count: count,
        truncated: false,
        next_cursor: None,
        warnings,
        next: Vec::new(),
    };
    output.list(&envelope, &footer)
}
