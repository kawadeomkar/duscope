//! `clean`: the plan of what to move to the Trash, or with `--permanent` to
//! delete, and, with `--yes` or `yes` typed at the prompt, acting on it.
//!
//! The items are paths and `--from` handles from `explain --json`: a
//! handle's MAC and expiry are checked, and its path must still hold the
//! device and inode it names. The plan is made against a saved scan:
//! `--scan`'s; else, with handles alone, the one `explain` read for them;
//! else the newest that holds the first item. Its root bounds what may
//! move, and its sizes are the plan's for each item still as it saw it. An
//! item that has changed since is measured from the tree, and a
//! `changed_since_scan` warning counts them, with the rescan that measures
//! the tree again; a handle's item that has changed fails the run
//! (`path_changed`). A directory that holds one the scan did not enter
//! counts what a walk found there too, as an upper bound. One a walk could
//! not read whole has no figure (`partial_read`): no `--expect-bytes` is met
//! then, and `--expect-item-bytes` refuses it. With no saved scan, the run
//! fails `scan_not_found`.
//!
//! A refused item makes the whole run a dry run (`refused_path`) unless
//! `--skip-refused`, and with it where every item is refused; so does a plan
//! whose `total_frees_bytes` is not within 1% of `--expect-bytes`
//! (`expectation_mismatch`), checked before anything is touched. Without
//! `--yes` nothing moves: on a terminal the plan is shown and `yes` asked for
//! once, what was typed before the question discarded; otherwise, or under
//! `--no-input`, the plan comes back with `confirmation_required`. The answer
//! may come long after the question: after `yes` the handles are checked
//! again and the plan made again ([`clean_recheck_until`]), and what it frees
//! now must lie within 1% of what it showed, or of `--expect-bytes`, or
//! nothing moves (`expectation_mismatch`, naming the items that changed). The
//! saved scan is not changed: after a move or a deletion an `index_untouched`
//! warning names the rescan that measures the tree again (for an import, a new
//! scan), and `next` holds it.
//!
//! The MCP tool `duscope_delete` runs this verb through two flags of its
//! own, never typed: `--expect-item-bytes`, one figure per `--from` in
//! their order, which refuses an item off by more than 1%, and a directory
//! whose bytes the saved scan did not measure whatever its figure; and
//! `--dry-run`, which answers the plan as a successful answer with no
//! prompt and no `--yes` hint, since a client asks for it as a plan, not a
//! confirmation.
//! Under a tool call, acting claims the call's point of no return
//! (`CallSignals::commit`) just before anything moves: a call cancelled,
//! past its deadline or whose client has gone by then (its input ended, or
//! a write to it failed) moves nothing (`interrupted`), and one committed
//! runs to its end. The plan's walks stop with the call, so a call given up
//! on frees the server's one worker rather than measuring on for no one.
//! Handles from different saved scans are a usage error: a plan is made
//! against one, and so is a handle beside a `--scan` or a path that leads
//! the plan to another scan than its own.
//!
//! From a shell, Ctrl-C while it acts stops the run between two items
//! ([`Interrupt`]): the item under way goes on to its end, and the run
//! reports what went and what was not reached, and exits 130
//! (`interrupted`).

use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use duscope_core::CoreError;
use duscope_core::clean::{
    CleanItem, CleanOutcome, Drift, KeptBy, KeptUnread, Method, Plan, UNEXPECTED,
    clean_execute_until, clean_plan_until, clean_recheck_until, reached,
};
use duscope_core::envelope::{
    CleanEnvelope, CleanQuery, CleanResult, ErrorObject, PlanItem, SCHEMA_VERSION, ScanBlock, Tool,
    Warning,
};
use duscope_core::handle::{Handle, Key};
use duscope_core::index::Index;
use duscope_core::live::Unread;
use duscope_core::query::{ExplainQuery, ScanSelector, SizeKind, TreeView, clock};

use super::explain::unresolved_last;
use super::next::{self, Hints};
use super::source::{
    LISTED_EXCLUDED, Lookup, core_failure, excluded_truncated, path_failure, read_block, scanned,
    stale_index,
};
use super::treemap::shell_quote;
use super::{Exit, Failure, scan};
use crate::cli::CleanArgs;
use crate::out::{self, Output, thousands};

/// `clean`.
pub fn run(args: &CleanArgs, index_dir: Option<&Path>, output: &Output) -> Result<(), Failure> {
    let lookup = Lookup::new(
        args.max_age.as_deref(),
        args.test_now.as_deref(),
        &args.trust,
        index_dir,
    )?;
    let cwd = super::working_dir_for(args.paths.iter().map(PathBuf::as_path))?;
    let mut items = Items::default();
    for path in &args.paths {
        items.push(resolved_as_far(unresolved_last(&cwd, path)), None, false);
    }
    let handle_scan = handles(args, lookup.dir.as_deref(), &mut items)?;
    item_figures_given(args)?;
    let first = items.list[0].path.clone();
    let scan = ["--scan", "scan_id"];
    let handle = ["the handle's scan id"; 2];
    // A plan is made from a saved scan: any but an index file --scan names
    // is in the index directory, refused without one before anything is
    // read.
    let (selector, named, path) = match (&args.scan, handle_scan.as_deref()) {
        (Some(text), _) => (
            lookup.named(super::source::selector(text, scan[0], scan[1])?)?,
            scan,
            None,
        ),
        (None, Some(id)) if args.paths.is_empty() => (
            super::source::selector(id, handle[0], handle[1])?,
            handle,
            None,
        ),
        (None, _) => {
            super::needed(lookup.dir.as_deref())?;
            (ScanSelector::Latest, scan, Some(first.as_path()))
        }
    };
    let Some(resolved) = lookup.resolve(&selector, named, path)? else {
        // One that cannot be read says so, as any path a command names
        // does: no scan may hold it because none could.
        return Err(match duscope_core::live::stat(&first) {
            Err(Unread::Io { source, .. }) => path_failure(&first, &source),
            _ => no_scan(&first),
        });
    };
    held_to_handles(handle_scan.as_deref(), &resolved.index)?;
    let caches = scan::cache_rules_at(
        args.caches_extra.as_deref(),
        args.caches_extra_at.as_deref(),
    )?;
    let env = plan_env(lookup.dir.as_deref());
    let q = ExplainQuery {
        caches: &caches,
        env: &env,
    };
    let method = if args.permanent {
        Method::Permanent
    } else {
        Method::Trash
    };
    let mut plan = planned(&items, &resolved.index, &q, method)?;
    let figures = item_figures(args);
    if !args.expect_item_bytes.is_empty() {
        plan.refuse_unexpected_items(&figures);
    }
    let query = query(args, &plan);

    // Nothing is touched past either: a refused item, or with --skip-refused
    // a plan that refuses every item, or a plan that frees other than
    // --expect-bytes says.
    let held_back = !plan.acts(args.skip_refused);
    let mismatch = args.expect_bytes.filter(|&n| !plan.meets(n));
    let blocked = held_back || mismatch.is_some();
    let moving = plan.acting_count();
    let scan_block = block(&resolved.index, &plan.plan.items);
    let mut warnings: Vec<Warning> = resolved
        .stale
        .then(|| stale_index(&resolved.index, &lookup.max_age))
        .into_iter()
        .chain(changed_since_scan(&resolved.index, plan.changed_count()))
        .chain(unread_items(plan.unread_count()))
        .chain(working_dir_in_plan(&plan))
        .chain(excluded_truncated(&scan_block, None))
        .collect();

    // On a terminal, without --yes, the plan is shown and `yes` asked for
    // once.
    let mut act = args.yes && !blocked;
    let mut asked = false;
    if !args.yes
        && !args.dry_run
        && !blocked
        && !args.no_input
        && moving > 0
        && !output.is_machine()
        && out::interactive()
    {
        let shown = envelope(&plan, None, &scan_block, &query, None, &warnings);
        output.clean(&shown, &plan_line(&plan, output), true)?;
        warnings.clear();
        asked = true;
        let question = match method {
            Method::Trash => "Type yes to move them to the Trash: ",
            Method::Permanent => "Type yes to delete them permanently: ",
        };
        act = out::ask(question).is_some_and(|a| a == "yes");
    }
    // The answer is to the plan shown, which may have waited for it a long
    // time: the handles are checked again, and the plan made again and held
    // to --expect-bytes or to what it showed, before anything moves.
    let mut drift = None;
    if act && asked {
        handles(args, lookup.dir.as_deref(), &mut Items::default())?;
        let now = rechecked(&plan, &items, &resolved.index, &q)?;
        drift = plan.drift(&now, args.expect_bytes);
        act = drift.is_none();
        plan = now;
    }
    let stopped = stopped_first(&mut act);
    // From a shell Ctrl-C stops the act between two items.
    let interrupt = (act && super::mcp::running_call().is_none()).then(Interrupt::arm);
    let never = AtomicBool::new(false);
    let stop = interrupt
        .as_ref()
        .map_or(&never, |interrupt| &*interrupt.flag);
    let outcome = act.then(|| clean_execute_until(&mut plan, stop));
    let interrupted = stop.load(Ordering::Relaxed) && plan.unreached_count() > 0;
    drop(interrupt);
    plan.plan.confirmation_required = !act && !blocked && !stopped && drift.is_none() && moving > 0;
    // What moved or was deleted is still in the saved scan.
    let changed =
        outcome.is_some_and(|o| o.trashed_count + o.deleted_count > 0 || o.freed_bytes > 0);
    if changed {
        warnings.push(index_untouched(&resolved.index, method));
    }

    let ended = stopped.then(|| stopped_failure(method));
    let ended = ended.or_else(|| interrupted.then(|| interrupted_failure(&plan, outcome)));
    let failure = ended.or_else(|| {
        failure(
            &plan,
            held_back,
            mismatch,
            drift.as_ref(),
            outcome,
            asked,
            args,
        )
    });
    let error = failure.as_ref().map(|f| {
        if interrupted {
            out::error_object(f)
        } else {
            run_error(f, &plan, outcome.is_some() && !blocked)
        }
    });
    let next = match outcome {
        Some(_) => renew(changed, &resolved.index),
        None if args.dry_run || stopped => Vec::new(),
        None => next(args, &plan, &scan_block),
    };
    let footer = footer(&plan, outcome, output);
    let answer = envelope(&plan, outcome, &scan_block, &query, error, &warnings);
    let answer = CleanEnvelope { next, ..answer };
    output.clean(&answer, &footer, !asked)?;
    match failure {
        Some(failure) => Err(failure.reported()),
        None => Ok(()),
    }
}

/// The variables a plan reads, `clean`'s and the viewer's alike: the
/// process's own, but `DUSCOPE_INDEX_DIR`, which names the command's index
/// directory, `index_dir`, whatever named it (`--index-dir`, the variable, the
/// configuration): the plan keeps it where it is.
pub(super) fn plan_env(index_dir: Option<&Path>) -> impl Fn(&str) -> Option<OsString> {
    move |name| match (name, index_dir) {
        ("DUSCOPE_INDEX_DIR", Some(dir)) => Some(dir.as_os_str().to_owned()),
        _ => std::env::var_os(name),
    }
}

/// `path`, which [`unresolved_last`] leaves as it was given where the folder
/// that holds it cannot be resolved (under one this user cannot search,
/// say), with the links above it followed as far as they can be
/// ([`reached`]): the read of it then fails as the folder that stops it does,
/// and not for a link on the way there. As bound for an MCP tool call, no
/// link of it is followed again.
fn resolved_as_far(path: PathBuf) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(dir), Some(name)) if super::mcp::bound_roots().is_none() => reached(dir).join(name),
        _ => path,
    }
}

/// Whether the item the plan's `error` is about was named by its path: the
/// message begins with the item's path, and no item with a handle has a path
/// it could begin with.
fn named_by_path(items: &[CleanItem], error: &CoreError) -> bool {
    let message = error.to_string();
    let mut named = items
        .iter()
        .filter(|item| message.starts_with(&format!("{} ", item.path.display())))
        .peekable();
    named.peek().is_some() && named.all(|item| item.handle.is_none())
}

/// What a run plans, in the plan's order: each item, and whether a handle
/// names it that was read from a saved scan.
#[derive(Default)]
struct Items {
    list: Vec<CleanItem>,
    of_scan: Vec<bool>,
}

impl Items {
    fn push(&mut self, path: PathBuf, handle: Option<(u64, u64)>, of_scan: bool) {
        self.list.push(CleanItem { path, handle });
        self.of_scan.push(of_scan);
    }

    /// `made`, a plan of these items against `index`, once the scan is held
    /// to the handles read from it ([`Plan::hold_handles`]): every plan of a
    /// run comes through here, a tool call's too.
    fn held(
        &self,
        made: Result<Plan, CoreError>,
        index: &Index,
        method: Method,
    ) -> Result<Plan, Failure> {
        made.and_then(|plan| plan.hold_handles(&self.of_scan, index).map(|()| plan))
            .map_err(|e| plan_failure(&self.list, e, method))
    }
}

/// The plan of `items` against `index`. Under an MCP tool call it stops
/// with the call (cancelled, past its deadline, its client gone), whose
/// answer no longer waits for it, and nothing moves.
fn planned(
    items: &Items,
    index: &Index,
    q: &ExplainQuery<'_>,
    method: Method,
) -> Result<Plan, Failure> {
    let stop = super::mcp::running_call().map_or_else(Arc::default, |call| call.cancel);
    let made = clean_plan_until(&items.list, index, q, method, &stop);
    items.held(made, index, method)
}

/// `shown`, the plan of `items` answered at the prompt, made again before
/// it acts ([`clean_recheck_until`]), failing as [`planned`] does.
fn rechecked(
    shown: &Plan,
    items: &Items,
    index: &Index,
    q: &ExplainQuery<'_>,
) -> Result<Plan, Failure> {
    let made = clean_recheck_until(shown, &items.list, index, q, &Arc::default());
    items.held(made, index, shown.method())
}

/// The failure of a plan that could not read a folder on the way to one it
/// never moves, which `error` and `kept` say: what names that folder is the
/// person's to set. A folder whose full path is too long is the right one, so
/// its path is what must change, and the same command fails until it does.
fn kept_failure(error: &CoreError, kept: &KeptUnread) -> Failure {
    let again = super::run_again();
    let failure = Failure::new(Exit::Runtime, "io_error", error.to_string()).for_the_user();
    if kept.too_long {
        let (folder, change) = match kept.by {
            KeptBy::Home => ("home", "move it to a shorter path"),
            KeptBy::CacheHome => (
                "default index directory",
                "set XDG_CACHE_HOME to a folder with a shorter path",
            ),
            KeptBy::IndexDir => (
                "index directory",
                "name one with a shorter path, with --index-dir, DUSCOPE_INDEX_DIR or the \
                 configuration's index_dir",
            ),
            KeptBy::Scan => ("saved scan", "move it to a shorter path"),
        };
        return failure.not_retryable().hint(format!(
            "The {folder}'s full path is longer than the 4,096 bytes clean can follow: {change}, \
             then {again} again"
        ));
    }
    failure.hint(match kept.by {
        KeptBy::Home => format!("Set HOME to the home folder, then {again} again"),
        KeptBy::CacheHome => {
            format!("Set XDG_CACHE_HOME to a folder that can be read, then {again} again")
        }
        KeptBy::IndexDir => format!(
            "Name an index directory that can be read, with --index-dir, DUSCOPE_INDEX_DIR or \
             the configuration's index_dir, then {again} again"
        ),
        KeptBy::Scan => format!("Check the folder, then {again} again"),
    })
}

/// The failure of a plan of `items` that could not be made.
fn plan_failure(items: &[CleanItem], error: CoreError, method: Method) -> Failure {
    if let Some(kept) = KeptUnread::of(&error) {
        return kept_failure(&error, kept);
    }
    match error {
        CoreError::PlanStopped => {
            log::info!(
                "the tool call was stopped before clean acted, while it planned: nothing is \
                 moved or deleted"
            );
            stopped_failure(method)
        }
        // Named by its path, an item has no handle to renew. In a race (it
        // was replaced while the plan read it), its path is right by now and
        // the same command plans it; where a file stands in a directory's
        // place nothing is under it, the same command meets it again, and
        // only what is there can be planned.
        error @ CoreError::PathChanged(_) if named_by_path(items, &error) => {
            let raced = error
                .to_string()
                .ends_with(" was replaced while it was being planned");
            let failure = core_failure(error)
                .hint("Check the path, then run duscope clean on what is there now");
            if raced {
                failure
            } else {
                failure.not_retryable()
            }
        }
        // A handle names the entry the saved scan saw, which its path no
        // longer holds: the same handle meets the same change however often
        // it is run, and only a new one, of what is there now, plans it.
        error @ CoreError::PathChanged(_) => core_failure(error).not_retryable(),
        // Nothing at an item's path, the plan's one `ScanNotFound`
        // (`clean_plan`): missing as any path a command names is, though no
        // run of clean goes without one.
        CoreError::ScanNotFound(message) => Failure::new(Exit::NotFound, "scan_not_found", message)
            .hint(format!("Check the path, then {} again", super::run_again())),
        error => core_failure(error),
    }
}

/// Under an MCP tool call, acting (`act`) is the call's point of no return,
/// claimed just before anything moves: whether the call was stopped first
/// (cancelled, past its deadline, its client gone), when `act` is cleared
/// and nothing moves. A call that commits is answered with what this run
/// did, however long it takes.
fn stopped_first(act: &mut bool) -> bool {
    let stopped = *act && super::mcp::running_call().is_some_and(|call| !call.commit());
    if stopped {
        log::info!("the tool call was stopped before clean acted: nothing is moved or deleted");
        *act = false;
    }
    stopped
}

/// Ctrl-C while `clean` acts, from a shell: SIGINT sets `flag`, which the
/// act reads before each item ([`clean_execute_until`]), and the watcher
/// says once on stderr that the run stops after the item under way, then
/// gives SIGINT its usual action back, so a second Ctrl-C ends the run at
/// once. Dropped once the act is over, it stands the watcher down, waits
/// for it, so that its line is written before the run's answer, says the
/// line itself if SIGINT came after the watcher stood down, and gives
/// SIGINT its usual action back. Where SIGINT was inherited ignored (a
/// background job) nothing is installed, and where the watcher cannot be
/// started SIGINT gets its action back at once: Ctrl-C then has its usual
/// effect, as for the scan's [`scan::Interrupts`].
struct Interrupt {
    flag: Arc<AtomicBool>,
    /// The watcher, which returns whether it said the line.
    watcher: Option<thread::JoinHandle<bool>>,
}

impl Interrupt {
    fn arm() -> Interrupt {
        let flag = Arc::new(AtomicBool::new(false));
        if !matches!(duscope_walk::cancel_on_interrupt(&flag), Ok(true)) {
            return Interrupt {
                flag,
                watcher: None,
            };
        }
        let watcher = thread::Builder::new()
            .name("interrupt".to_owned())
            .spawn(|| {
                let interrupted = duscope_walk::wait_for_interrupt();
                if interrupted {
                    stopping();
                    let _ = duscope_walk::restore_interrupt();
                }
                interrupted
            });
        if watcher.is_err() {
            let _ = duscope_walk::restore_interrupt();
        }
        Interrupt {
            flag,
            watcher: watcher.ok(),
        }
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            duscope_walk::stand_down_interrupt();
            let said = watcher.join().unwrap_or(false);
            let _ = duscope_walk::restore_interrupt();
            if !said && self.flag.load(Ordering::Relaxed) {
                stopping();
            }
        }
    }
}

/// The line on stderr that says Ctrl-C was heard.
fn stopping() {
    out::stderr_line(
        "duscope: interrupted: clean stops once the item under way is done (Ctrl-C again \
         stops it at once)",
    );
}

/// The failure of a run Ctrl-C stopped between two items: how many went,
/// how many failed, and which were not reached, each left where it is.
fn interrupted_failure(plan: &Plan, outcome: Option<CleanOutcome>) -> Failure {
    let outcome = outcome.unwrap_or_default();
    let (moved, done) = match plan.method() {
        Method::Trash => ("moved", outcome.trashed_count),
        Method::Permanent => ("deleted", outcome.deleted_count),
    };
    let left: Vec<&str> = plan
        .plan
        .items
        .iter()
        .filter(|item| item.action != "refused" && item.outcome.is_none())
        .map(|item| item.path.as_str())
        .collect();
    let failed = match outcome.failed_count {
        0 => String::new(),
        n => format!(", {} failed", thousands(n)),
    };
    let shown = &left[..left.len().min(PLACES)];
    let more = left.len() - shown.len();
    let mut paths = shown.join(", ");
    if more > 0 {
        let _ = write!(paths, " and {} more", thousands(more as u64));
    }
    let acting = done + outcome.failed_count + left.len() as u64;
    Failure::new(
        Exit::Interrupted,
        "interrupted",
        format!(
            "interrupted: {} of the {} items {} {moved}{failed}, and {} {} not reached: {paths}",
            thousands(done),
            thousands(acting),
            if done == 1 { "was" } else { "were" },
            thousands(left.len() as u64),
            if left.len() == 1 { "was" } else { "were" },
        ),
    )
    .hint("Run duscope clean again to plan what is left")
}

/// The failure of a run whose MCP tool call was stopped (cancelled, past
/// its deadline, its client gone) before it acted: nothing was moved or
/// deleted. The call was answered already, or is owed no answer.
fn stopped_failure(method: Method) -> Failure {
    let moved = match method {
        Method::Trash => "moved",
        Method::Permanent => "deleted",
    };
    Failure::new(
        Exit::Interrupted,
        "interrupted",
        format!("the tool call was stopped before anything was {moved}, so nothing was"),
    )
    .hint("Call the tool again for a new plan")
}

/// `--expect-item-bytes` gives one figure per `--from` handle, or none.
fn item_figures_given(args: &CleanArgs) -> Result<(), Failure> {
    if args.expect_item_bytes.is_empty() || args.expect_item_bytes.len() == args.from.len() {
        return Ok(());
    }
    Err(Failure::new(
        Exit::Usage,
        "usage",
        "--expect-item-bytes takes one figure per --from handle",
    )
    .hint("Give one --expect-item-bytes for each --from, in the same order"))
}

/// What each item should free, in the plan's order: none for the paths,
/// which come first, then `--expect-item-bytes`' figures, one for each
/// `--from` handle, in their order.
fn item_figures(args: &CleanArgs) -> Vec<Option<u64>> {
    std::iter::repeat_n(None, args.paths.len())
        .chain(args.expect_item_bytes.iter().copied().map(Some))
        .collect()
}

/// What `clean` was asked, with the items as `plan` names them.
fn query(args: &CleanArgs, plan: &Plan) -> CleanQuery {
    CleanQuery {
        command: "clean",
        paths: plan
            .plan
            .items
            .iter()
            .map(|item| item.path.clone())
            .collect(),
        handle_count: args.from.len() as u64,
        yes: args.yes,
        skip_refused: args.skip_refused,
        permanent: args.permanent,
        expect_bytes: args.expect_bytes,
    }
}

/// No saved scan holds the first item: a plan needs one, for the root that
/// bounds what may move and for its sizes. Under an MCP tool call the hint
/// names the tool that saves one, not the command line's flags.
fn no_scan(first: &Path) -> Failure {
    let dir = first.parent().unwrap_or(first).to_string_lossy();
    Failure::new(
        Exit::NotFound,
        "scan_not_found",
        format!(
            "no saved scan holds {}: clean plans from a saved scan",
            first.display()
        ),
    )
    .hint(if super::mcp::running_call().is_some() {
        // Here the items' handles name no saved scan (explain read the
        // entries themselves): the next call plans from the one duscope_scan
        // saves, the newest.
        format!("Call duscope_scan with root set to {dir} first, then duscope_delete again")
    } else {
        format!(
            "Run duscope scan --save {} first, or name a saved scan with --scan",
            shell_quote(&dir)
        )
    })
}

/// The scan block of the saved scan the plan's sizes come from, read at
/// the plan's `items` it holds: the excluded directories and volumes within
/// them, the first excluded directories as a list names them.
fn block(index: &Index, items: &[PlanItem]) -> ScanBlock {
    let size = if index.meta().size_kind == "apparent" {
        SizeKind::Apparent
    } else {
        SizeKind::Allocated
    };
    let held: Vec<u32> = items
        .iter()
        .filter_map(|item| {
            let rel = index.below_root(Path::new(OsStr::from_bytes(&item.path_bytes)))?;
            index.lookup(rel)
        })
        .collect();
    read_block(index, &held, size, Some(LISTED_EXCLUDED))
}

/// Why the run did not do all it was asked, if it did not: a refused item
/// without `--skip-refused`, or with it every item refused (`refused`), a
/// plan that frees other than `--expect-bytes` says (`mismatch`, the bytes
/// expected), a plan that changed while the question waited for its answer
/// (`drift`), an item that could not be moved or deleted, or a plan that
/// waits for a yes (`asked`: the prompt was answered otherwise).
fn failure(
    plan: &Plan,
    refused: bool,
    mismatch: Option<u64>,
    drift: Option<&Drift>,
    outcome: Option<CleanOutcome>,
    asked: bool,
    args: &CleanArgs,
) -> Option<Failure> {
    let (moved, verb) = match plan.method() {
        Method::Trash => ("moved", "move"),
        Method::Permanent => ("deleted", "delete"),
    };
    if refused {
        if let Some(failure) = unexpected(plan, &item_figures(args), moved) {
            return Some(failure);
        }
        return Some(refused_failure(plan, verb, moved));
    }
    if let Some(expected) = mismatch {
        let unknown = plan
            .plan
            .items
            .iter()
            .find(|item| item.action != "refused" && item.frees_bytes.is_none());
        let message = match unknown {
            Some(item) => format!(
                "{} could not be read whole, so what it frees is not known and --expect-bytes \
                 {} cannot be met: nothing was {moved}",
                item.path,
                thousands(expected)
            ),
            None => format!(
                "the plan frees {} bytes, not within 1% of --expect-bytes {}, so nothing was \
                 {moved}",
                thousands(plan.plan.total_frees_bytes),
                thousands(expected)
            ),
        };
        return Some(
            Failure::new(Exit::Runtime, "expectation_mismatch", message)
                .hint("Run duscope clean without --yes and review the plan again"),
        );
    }
    if let Some(drift) = drift {
        let message = drift.message(&|n| format!("{} bytes", thousands(n)), moved);
        return Some(
            Failure::new(Exit::Runtime, "expectation_mismatch", message)
                .hint("Run duscope clean again to plan what is there now"),
        );
    }
    if let Some(outcome) = outcome {
        return first_error(plan).map(|error| {
            let done = match plan.method() {
                Method::Trash => outcome.trashed_count,
                Method::Permanent => outcome.deleted_count,
            };
            let failed = outcome.failed_count;
            // Some went: a reader of this line alone, as an MCP client's
            // text is, must not take it that nothing did.
            let message = if done > 0 {
                let rest = if failed > 1 {
                    format!("{} were not, the first: ", thousands(failed))
                } else {
                    "one was not: ".to_owned()
                };
                format!(
                    "{} of the {} items {} {moved}; {rest}{}",
                    thousands(done),
                    thousands(done + failed),
                    if done == 1 { "was" } else { "were" },
                    error.message
                )
            } else if failed > 1 {
                format!(
                    "{} items were not {moved}; the first: {}",
                    thousands(failed),
                    error.message
                )
            } else {
                error.message.clone()
            };
            let mut failure = Failure::new(Exit::Runtime, error.code, message);
            failure.hint.clone_from(&error.hint);
            failure
        });
    }
    // The tool's dry run is a plan, not a question left open.
    if args.dry_run {
        return None;
    }
    (plan.acting_count() > 0).then(|| {
        let (message, hint) = match plan.method() {
            Method::Trash => (
                "nothing was moved: clean moves items to the Trash only with --yes",
                "Rerun the command with --yes to move them to the Trash",
            ),
            Method::Permanent => (
                "nothing was deleted: clean deletes items only with --yes",
                "Rerun the command with --yes to delete them permanently",
            ),
        };
        let message = if asked {
            format!("the answer was not yes, so nothing was {moved}")
        } else {
            message.to_owned()
        };
        Failure::new(Exit::Runtime, "confirmation_required", message).hint(hint)
    })
}

/// The run's failure where the plan refused items and `--skip-refused` was
/// not given, or where it refused every item: nothing was `moved`.
fn refused_failure(plan: &Plan, verb: &str, moved: &str) -> Failure {
    let cannot = match plan.method() {
        Method::Trash => "cannot be moved to the Trash",
        Method::Permanent => "cannot be deleted",
    };
    let mut message = format!(
        "{} of the {} items {cannot}, so nothing was {moved}",
        thousands(plan.refused_count() as u64),
        thousands(plan.plan.items.len() as u64)
    );
    // A tool's reply may leave out the plan's last items, to fit the
    // client's limit: the message names the refused ones itself.
    let places = refused_places(plan, true);
    if super::mcp::running_call().is_some() && !places.is_empty() {
        message.push_str(": ");
        message.push_str(&places);
    }
    // The person's to settle, as each refused item's own error is: one
    // envelope says one thing.
    Failure::new(Exit::Runtime, "refused_path", message)
        .hint(refused_hint(plan, verb))
        .for_the_user()
}

/// What to do about a plan's refused items, which stopped the run: from a
/// shell, `--skip-refused` to `verb` the others, where there are any; under
/// an MCP tool call, which takes no such flag, call again without them.
fn refused_hint(plan: &Plan, verb: &str) -> String {
    if super::mcp::running_call().is_some() {
        "Call duscope_delete again without the refused items the message names by their place \
         in items"
            .to_owned()
    } else if plan.acting_count() == 0 {
        "Run duscope clean on other items: the plan gives the reason each of these is refused"
            .to_owned()
    } else {
        format!("Rerun duscope clean with --skip-refused to {verb} the others")
    }
}

/// The most refused items a tool call's message names.
const PLACES: usize = 10;

/// A plan's refused items by their place in a tool call's items, which are
/// the plan's, in order, each with its reason where `reasons` asks for it:
/// the first [`PLACES`], and how many more; empty for none.
fn refused_places(plan: &Plan, reasons: bool) -> String {
    let refused: Vec<String> = plan
        .plan
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.action == "refused")
        .map(|(at, item)| match item.reason.unwrap_or("refused") {
            reason if reasons => format!("items[{at}] ({reason})"),
            _ => format!("items[{at}]"),
        })
        .collect();
    let more = refused.len().saturating_sub(PLACES);
    match &refused[..refused.len().min(PLACES)] {
        [] => String::new(),
        [one] if more == 0 => one.clone(),
        [first @ .., last] if more == 0 => format!("{} and {last}", first.join(", ")),
        shown => format!("{} and {more} more", shown.join(", ")),
    }
}

/// The failure of a run whose only refused items are the ones
/// `--expect-item-bytes` refused: which figure the first one missed. Under
/// an MCP tool call it names them all by their place first
/// ([`refused_places`]), as [`refused_failure`] does: the tool's text block
/// is cut short, and the first one's path alone can fill it.
fn unexpected(plan: &Plan, expected: &[Option<u64>], moved: &str) -> Option<Failure> {
    let items = &plan.plan.items;
    if !items
        .iter()
        .filter(|item| item.action == "refused")
        .all(|item| item.reason == Some(UNEXPECTED))
    {
        return None;
    }
    let (at, item) = items
        .iter()
        .enumerate()
        .find(|(_, item)| item.reason == Some(UNEXPECTED))?;
    let mut count = format!(
        "{} of the {} items free other than they were expected to, so nothing was {moved}",
        thousands(plan.refused_count() as u64),
        thousands(items.len() as u64),
    );
    if super::mcp::running_call().is_some() {
        count.push_str(": ");
        // One reason for them all, which the sentence gives: repeated ten
        // times it would push the first one's figures, and the hint, out of
        // the text.
        count.push_str(&refused_places(plan, false));
        if plan.refused_count() > 1 {
            count.push_str("; the first");
        }
    }
    // A directory a walk could not read whole: nothing says what it frees.
    if item.frees_bytes.is_none() {
        let message = format!(
            "{count}: {} could not be read whole, so what it frees is not known",
            item.path
        );
        return Some(
            Failure::new(Exit::Runtime, "expectation_mismatch", message)
                .hint("Make what is under it readable, then explain it again"),
        );
    }
    // A directory the saved scan did not measure, or not all of: what it
    // frees comes from the plan's own walk, so no figure is met until a
    // scan measures it.
    let frees = item.frees_bytes.filter(|_| !plan.unmeasured(at));
    let Some(frees) = frees else {
        let message = format!(
            "{count}: the saved scan does not hold everything under {}, so no figure from it \
             can be checked",
            item.path
        );
        return Some(
            Failure::new(Exit::Runtime, "expectation_mismatch", message).hint(
                "Rescan the directory that holds it (duscope_scan, or duscope rescan), then \
                 explain it again for a handle and its bytes",
            ),
        );
    };
    let message = format!(
        "{count}: {} frees {} bytes, not within 1% of {}",
        item.path,
        thousands(frees),
        thousands(expected.get(at).copied().flatten().unwrap_or(0)),
    );
    Some(
        Failure::new(Exit::Runtime, "expectation_mismatch", message)
            .hint("Review the plan's frees_bytes for each item and pass them as expect_bytes"),
    )
}

/// Verifies each `--from` handle with the key in the index directory and
/// adds its path to `items`, with the device and inode it names; the scan
/// the handles answered from, when one names one. Handles from different
/// saved scans are a usage error: the plan is made against one, and an item
/// would be held to a scan that never saw it.
fn handles(
    args: &CleanArgs,
    dir: Option<&Path>,
    items: &mut Items,
) -> Result<Option<String>, Failure> {
    if args.from.is_empty() {
        return Ok(None);
    }
    // The key is in the index directory: refused without one.
    let key = Key::open(super::needed(dir)?).map_err(core_failure)?;
    let mut scan: Option<String> = None;
    for token in &args.from {
        // The clock, not --test-now: a handle holds fifteen minutes.
        let payload = Handle::verify(&key, token, clock::now()).map_err(core_failure)?;
        match &scan {
            _ if payload.scan_id.is_empty() => {}
            None => scan = Some(payload.scan_id.clone()),
            Some(first) if *first != payload.scan_id => {
                return Err(Failure::new(
                    Exit::Usage,
                    "usage",
                    format!(
                        "the --from handles come from two saved scans, {first} and {}: clean \
                         plans against one",
                        payload.scan_id
                    ),
                )
                .hint("Run duscope clean once for each saved scan's handles"));
            }
            Some(_) => {}
        }
        items.push(
            PathBuf::from(OsStr::from_bytes(&payload.path)),
            Some((payload.dev, payload.ino)),
            !payload.scan_id.is_empty(),
        );
    }
    Ok(scan)
}

/// A plan against another saved scan than the one the `--from` handles
/// were read from (`handle_scan`) is a usage error, as handles of two
/// scans are: each handle's item is held to the rows of the scan `explain`
/// read it from, and another scan's rows would hold it to what that scan
/// saw, which may be the item as it is now, however it changed since.
fn held_to_handles(handle_scan: Option<&str>, index: &Index) -> Result<(), Failure> {
    let plan_scan = index.meta().scan_id.as_str();
    match handle_scan {
        Some(id) if id != plan_scan => Err(Failure::new(
            Exit::Usage,
            "usage",
            format!(
                "the --from handles come from saved scan {id}, and this plan would be made \
                 against saved scan {plan_scan}: a handle is held to the scan explain read it \
                 from"
            ),
        )
        .hint(format!(
            "Run duscope clean with the --from handles alone, or with --scan {id}"
        ))),
        _ => Ok(()),
    }
}

/// The envelope of `plan`.
fn envelope(
    plan: &Plan,
    outcome: Option<CleanOutcome>,
    scan: &ScanBlock,
    query: &CleanQuery,
    error: Option<ErrorObject>,
    warnings: &[Warning],
) -> CleanEnvelope {
    let outcome = outcome.unwrap_or_default();
    CleanEnvelope {
        ok: error.is_none(),
        schema_version: SCHEMA_VERSION,
        tool: Tool::CURRENT,
        scan: Some(scan.clone()),
        query: query.clone(),
        result: CleanResult {
            plan: plan.plan.clone(),
            trashed_count: outcome.trashed_count,
            trashed_bytes: outcome.trashed_bytes,
            deleted_count: outcome.deleted_count,
            freed_bytes: outcome.freed_bytes,
        },
        error,
        warnings: warnings.to_vec(),
        next: Vec::new(),
    }
}

/// The run's error, for `failure`: once the plan was acted on (`acted`),
/// the first failed item's own error, as the plan holds it, with the run's
/// message, which says how many of the items went.
fn run_error(failure: &Failure, plan: &Plan, acted: bool) -> ErrorObject {
    match first_error(plan).filter(|_| acted) {
        Some(error) => ErrorObject {
            message: failure.message.clone(),
            ..error.clone()
        },
        None => out::error_object(failure),
    }
}

/// The first item that could not be moved or deleted: its error.
fn first_error(plan: &Plan) -> Option<&ErrorObject> {
    plan.plan.items.iter().find_map(|item| item.error.as_ref())
}

/// The command that measures `index`'s tree again: a rescan of it, named as
/// `next` names it; for an import, which has no scan options to rescan
/// with, a new scan of its root.
pub(super) fn measure_again(index: &Index) -> String {
    if scanned(index) {
        let id = index.meta().scan_id.to_string();
        next::command("rescan", None, &[], &id, index.file())
    } else {
        let root = index.root_path().to_string_lossy();
        format!("duscope scan --save {}", shell_quote(&root))
    }
}

/// The `changed` items differ from the saved scan's rows, so the plan
/// measured them from the tree; none when there are none.
fn changed_since_scan(index: &Index, changed: usize) -> Option<Warning> {
    (changed > 0).then(|| Warning {
        code: "changed_since_scan",
        message: format!(
            "{} changed since the saved scan, so the plan measured {} from the tree",
            count(changed, "item"),
            if changed == 1 { "it" } else { "them" }
        ),
        count: Some(changed as u64),
        hint: Some(format!(
            "Run {} to measure the tree again",
            measure_again(index)
        )),
    })
}

/// `unread` items could not be read whole, so what they free is not known;
/// none when there are none.
fn unread_items(unread: usize) -> Option<Warning> {
    (unread > 0).then(|| Warning {
        code: "partial_read",
        message: format!(
            "{} could not be read whole while the plan measured {}, so what {} is not known",
            count(unread, "item"),
            if unread == 1 { "it" } else { "them" },
            if unread == 1 { "it frees" } else { "they free" },
        ),
        count: Some(unread as u64),
        hint: Some("Make what is under it readable, then run duscope clean again".to_owned()),
    })
}

/// The plan acts on the working directory, or on one it lies in: it goes
/// too, and the shell that ran the command, which is in it, is left in a
/// folder that is in the Trash or gone; under an MCP tool call that is the
/// server's. None when the plan takes neither, or when the working directory
/// cannot be read: it is gone already.
fn working_dir_in_plan(plan: &Plan) -> Option<Warning> {
    let cwd = std::env::current_dir().ok()?;
    let item = plan.taking(&cwd)?;
    let goes = match plan.method() {
        Method::Trash => "moves to the Trash",
        Method::Permanent => "is deleted",
    };
    Some(Warning {
        code: "working_dir_in_plan",
        message: format!(
            "{} is or holds the working directory, which {goes} with it",
            item.path
        ),
        count: None,
        hint: Some(
            if super::mcp::running_call().is_some() {
                "Start duscope mcp in a folder outside it first"
            } else {
                "Run cd to change to a folder outside it first"
            }
            .to_owned(),
        ),
    })
}

/// The saved scan is not changed by a move or a deletion: the command
/// [`measure_again`] names measures the tree again.
fn index_untouched(index: &Index, method: Method) -> Warning {
    let command = measure_again(index);
    let what = match method {
        Method::Trash => "what moved to the Trash",
        Method::Permanent => "what was deleted",
    };
    Warning {
        code: "index_untouched",
        message: format!("the saved scans still hold {what}: they are never changed"),
        count: None,
        hint: Some(format!("Run {command} to measure the tree again")),
    }
}

/// `clean`'s hint once it acted: when something moved or was deleted
/// (`changed`), the rescan that measures the tree again, as `scans --check`
/// suggests it. None when nothing changed, whose items' errors say what to
/// do, nor for an import, which a rescan refuses.
fn renew(changed: bool, index: &Index) -> Vec<String> {
    if !changed || !scanned(index) {
        return Vec::new();
    }
    let id = index.meta().scan_id.to_string();
    let root = index.root_path().to_string_lossy();
    Hints::new(Some(&id), Some(index.file()))
        .map(|mut hints| hints.run("rescan", Some(&root), &[]).done())
        .unwrap_or_default()
}

/// `clean`'s hint for a plan that waits for a yes: the same items against
/// the same saved scan with `--yes` (a handle's item by its handle again).
/// None for a path that is not UTF-8, which a command line cannot carry.
fn next(args: &CleanArgs, plan: &Plan, scan: &ScanBlock) -> Vec<String> {
    if !plan.plan.confirmation_required {
        return Vec::new();
    }
    let mut command = String::from("duscope clean");
    // The plan holds the paths first, in their order, then the handles'.
    for item in plan.plan.items.iter().take(args.paths.len()) {
        let Ok(path) = std::str::from_utf8(&item.path_bytes) else {
            return Vec::new();
        };
        let _ = write!(command, " {}", shell_quote(path));
    }
    for token in &args.from {
        let _ = write!(command, " --from {}", shell_quote(token));
    }
    if let Some(selector) = args.scan.as_deref().or(scan.id.as_deref()) {
        let _ = write!(command, " --scan {}", shell_quote(selector));
    }
    for file in &args.trust {
        let Some(file) = file.to_str() else {
            return Vec::new();
        };
        let _ = write!(command, " --trust {}", shell_quote(file));
    }
    if args.skip_refused {
        command.push_str(" --skip-refused");
    }
    if args.permanent {
        command.push_str(" --permanent");
    }
    if let Some(n) = args.expect_bytes {
        let _ = write!(command, " --expect-bytes {n}");
    }
    command.push_str(" --yes");
    vec![command]
}

/// The plan in one line: what it would move or delete.
fn plan_line(plan: &Plan, output: &Output) -> String {
    let refused = plan.refused_count();
    let (to, freed) = match plan.method() {
        Method::Trash => ("move to the Trash", "freed once the Trash is emptied"),
        Method::Permanent => ("delete permanently", "freed"),
    };
    let mut line = format!(
        "{} to {to}: {} on disk, {} {freed}",
        count(plan.acting_count(), "item"),
        output.units.size(plan.plan.total_allocated_bytes),
        output.units.size(plan.plan.total_frees_bytes),
    );
    if refused > 0 {
        let _ = write!(line, " · {} refused", thousands(refused as u64));
    }
    line
}

/// The line under the table: what moved or was deleted, or what would be.
fn footer(plan: &Plan, outcome: Option<CleanOutcome>, output: &Output) -> String {
    let items = |n: u64| count(usize::try_from(n).unwrap_or(usize::MAX), "item");
    match (outcome, plan.method()) {
        (Some(o), Method::Trash) => {
            let mut line = format!(
                "moved {} to the Trash, {} (not yet freed)",
                items(o.trashed_count),
                output.units.size(o.trashed_bytes)
            );
            if o.failed_count > 0 {
                let _ = write!(line, " · {} not moved", thousands(o.failed_count));
            }
            line
        }
        (Some(o), Method::Permanent) => {
            let mut line = format!(
                "deleted {}, {} freed",
                items(o.deleted_count),
                output.units.size(o.freed_bytes)
            );
            if o.failed_count > 0 {
                let _ = write!(line, " · {} not deleted", thousands(o.failed_count));
            }
            line
        }
        (None, Method::Trash) => format!("{} · dry run: nothing moved", plan_line(plan, output)),
        (None, Method::Permanent) => {
            format!("{} · dry run: nothing deleted", plan_line(plan, output))
        }
    }
}

/// `n` things, the noun in the plural past one.
fn count(n: usize, noun: &str) -> String {
    format!(
        "{} {noun}{}",
        thousands(n as u64),
        if n == 1 { "" } else { "s" }
    )
}
