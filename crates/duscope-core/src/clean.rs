//! `clean`: the plan of what to move to the Trash or delete, and acting on
//! it.
//!
//! A plan is made against one saved scan. An item's facts come from it, as
//! `explain` reads them: its bytes, its links outside it and the command
//! that regenerates it. What deleting it frees is the plan's: its bytes less
//! those a link or clone member outside the plan keeps, so a file whose
//! other links lie elsewhere frees 0, and two links both in the plan free
//! their bytes once.
//!
//! The scan's figures stand only for an item that is still what the scan
//! saw. A file is compared with its row (kind, modification and change
//! times, apparent and allocated size, links) through the `lstat` the plan
//! takes anyway; a directory is walked, and the files, directories, apparent
//! and allocated bytes and newest modification and change times under it
//! compared with its rows, leaving out what lies under a directory the scan
//! listed without entering. The change time is what a program cannot set:
//! it moves when a file's time is restored after a write and when a link to
//! it goes elsewhere. An item that differs has changed since the scan
//! ([`Plan::changed_count`]): it is planned from the tree, as an item the
//! scan does not hold (made since) is, from a fresh `stat`, a directory with
//! its walk, whose bytes it frees at most (`upper_bound`); a directory the
//! scan did not enter is planned the same way, without having changed. A
//! file with other links that has changed frees its bytes at most, once
//! however many of its links the plan holds. An item from a handle that has
//! changed since the scan fails the plan ([`CoreError::PathChanged`]): the
//! handle signs what the scan saw.
//!
//! A directory that holds one the scan did not enter, with bytes under it,
//! keeps the scan's figures with those bytes added, and is an `upper_bound`:
//! moving it moves them too. A directory a walk could not read whole has no
//! figure at all (`frees_bytes` null, [`Plan::unread_count`]): what the walk
//! missed is not known, and a figure from what it reached would look like a
//! measurement, so no expectation is met by it.
//!
//! An item is refused, with its `reason`, when it is a symbolic link, a
//! firmlink, a mount point, the scan's root (or `/`), the home or a directory
//! that holds it, an index directory, one that holds it or anything in it, on
//! a read-only volume, or outside the scan's root. For the Trash a directory
//! that holds a mount point, at any depth, is refused as one (`mount_point`),
//! and so is one whose mounts the system cannot tell: a move renames the
//! directory with every volume mounted in it, which stays mounted in the Trash
//! and is emptied with it. The mount table says so, read for the plan and
//! again just before each move, and so does the walk that compares a directory
//! with its rows, which meets a mount it does not enter (a mount point spelled
//! otherwise than the table has it). A deletion never crosses a mount, and
//! stops at one. A refusal is a fact of the plan; whether it stops the run
//! (`--skip-refused`) and whether the plan is acted on (`--yes`, the prompt)
//! is the binary's to decide, which calls [`clean_execute`] only then.
//!
//! A mount point is what [`CheckedDir::mount_point`] says is one. On
//! Linux that is a directory on another device than its parent, or the
//! root of a mount (a file bind mount too), and a file on another device
//! than its directory only where the system cannot tell whether it is a
//! mount's root: overlayfs reports the files of a merged directory on the
//! devices of the layers under it.
//!
//! A plan's [`Method`] is the Trash or `--permanent`. [`clean_execute`]
//! moves each item to the Trash through `duscope-walk`, after checking that
//! what is at its path is still what the plan saw (its device and inode),
//! and never falls back to removing it. With `--permanent` it deletes each
//! item through `duscope-walk`'s descriptor walk: every component of the
//! path opened without following a symbolic link, the item's device and
//! inode checked again before anything is removed, a directory emptied
//! bottom up, never across a mount nor into a btrfs subvolume, whose hints
//! name `umount` and `btrfs subvolume delete`, nor a folder with more than
//! one hard link; only then is `freed_bytes` counted, as the bytes on disk of
//! each inode whose last link went.
//!
//! A plan shown and answered is made again before it acts
//! ([`clean_recheck_until`]): what arrives in a directory while the question
//! waits would otherwise go with it, unasked. Each item still at its path as
//! the plan saw it (its device and inode) is measured again; one gone or
//! replaced since, or refused now, fails on its own and moves nothing, as the
//! act's own checks would leave it, the refused one shown as refused with its
//! reason. [`Plan::drift`] then holds what the items that act free now to
//! `--expect-bytes`, or, without it, to what they freed in the plan shown,
//! within 1%: beyond it nothing is acted on. What the act counts
//! (`trashed_bytes`) is then what the items measured just before it, for each
//! item the move reports moved.
//!
//! [`within_one_percent`] is `--expect-bytes`' test, made before anything is
//! touched. [`Plan::refuse_unexpected_items`] holds each item to its own
//! figure, for a caller that names what each item should free (the MCP
//! tool): an item off by more than 1% is refused, a fact of the plan like
//! any other refusal, and so is a directory whose bytes no saved scan
//! measured (made since the scan, not entered by it, or holding what it did
//! not enter), whatever its figure: `explain` gives none for what it never
//! read, and the walk that prices it is the plan's own.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use duscope_walk::{
    CheckedDir, DirId, Entry, EntryStat, Flags, HeldRoot, Kind, RemoveError, ScanEvent, Share,
    Skip, TrashError, WalkOptions,
};
use rusqlite::OptionalExtension as _;
use unicode_normalization::UnicodeNormalization as _;

use crate::CoreError;
use crate::envelope::{CleanPlan, ErrorObject, Explain, PlanItem, name_fields, path_fields};
use crate::handle::KEY_FILE;
use crate::index::reader::range::{Ascending, Held, Pass, dir_at, file_at, sum};
use crate::index::reader::{Placed, layout_error, misplaced, own_size};
use crate::index::writer::{AUTOMOUNT, EXCLUDED, EXCLUDED_CACHE, FIRMLINK};
use crate::index::{Index, IndexVolume, default_dir};
use crate::live::{InDir, Unread};
use crate::query::explain::excluded_bytes;
use crate::query::{ExplainQuery, TreeView, explain, explain_stat, kind_name};

mod left_out;

use left_out::LeftOut;

/// An item to plan: its path, absolute, with every symbolic link above its
/// last component resolved and the last one kept, and, for an item from a
/// handle, the device and inode the handle names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanItem {
    /// The path.
    pub path: PathBuf,
    /// `(dev, ino)` from a verified handle: what must still be at the path.
    pub handle: Option<(u64, u64)>,
}

/// How a plan acts on its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Move them to the Trash, which keeps them until it is emptied.
    Trash,
    /// Delete them (`--permanent`).
    Permanent,
}

impl Method {
    /// Its name in the plan: `method`, and the `action` of each item not
    /// refused.
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Trash => "trash",
            Method::Permanent => "permanent",
        }
    }
}

/// A plan: the envelope's, and what each item was when planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// The plan as the envelope prints it.
    pub plan: CleanPlan,
    /// How it acts.
    method: Method,
    /// Each item's `(dev, ino)` when planned, in the plan's order.
    idents: Vec<(u64, u64)>,
    /// Where each item's figures come from, in the plan's order.
    priced: Vec<Priced>,
    /// Whether the saved scan gave a row for each item, in the plan's order.
    in_scan: Vec<bool>,
    /// The bytes on disk the plan's own walk met of each item, each inode
    /// once, where one walked it: counted the same way in every plan, where
    /// an item's `allocated_bytes` may come from the scan in one and from
    /// the tree in the next, and the two count a link apart.
    walked: Vec<Option<u64>>,
}

/// Where an item's figures come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Priced {
    /// The saved scan: the item is what its rows say, or is refused (its
    /// figures move nothing).
    Scan,
    /// The saved scan, and a walk for what the scan did not read under the
    /// item: what its rows hold has not changed, but a directory under it
    /// the scan listed without entering holds bytes, or a file the scan's
    /// excludes left out, or the walk could not read all of it.
    Partly,
    /// The tree, the scan having no figures for it: an item made since the
    /// scan, a directory it listed without entering, or one that holds rows
    /// under such a directory, which no walk compares with the tree.
    Unscanned,
    /// The tree, the item having changed since the scan: it differs from
    /// its rows.
    Changed,
}

impl Plan {
    /// Fails ([`CoreError::IndexCorrupt`]) where `index`, the saved scan the
    /// plan is made against, gave no row for an item whose handle was read
    /// from it, which `of_scan` says of each item, in the plan's order.
    /// `explain` found the entry there by the lookup the plan asks again, so
    /// a scan that no longer finds it is damaged. A handle `explain` made with
    /// no saved scan names none, and its item is the tree's.
    pub fn hold_handles(&self, of_scan: &[bool], index: &Index) -> Result<(), CoreError> {
        let rows = self.plan.items.iter().zip(&self.in_scan).zip(of_scan);
        for ((item, in_scan), of_scan) in rows {
            if *of_scan && !in_scan {
                return Err(index.corrupt(&layout_error(format!(
                    "it has no row for {}, whose handle was read from it",
                    item.path
                ))));
            }
        }
        Ok(())
    }

    /// The items that changed since the saved scan, whose figures come from
    /// the tree: the `changed_since_scan` warning's count.
    pub fn changed_count(&self) -> usize {
        self.priced
            .iter()
            .filter(|&&priced| priced == Priced::Changed)
            .count()
    }

    /// The items not refused that a walk could not read whole, whose
    /// `frees_bytes` is null: what they free is not known.
    pub fn unread_count(&self) -> usize {
        self.plan
            .items
            .iter()
            .filter(|item| item.action != "refused" && item.frees_bytes.is_none())
            .count()
    }

    /// Whether item `at` is a directory whose bytes no saved scan measured,
    /// or not all of them: one made since the scan, one it listed without
    /// entering, or one that holds such a directory with bytes under it.
    /// Some of its figures come from a walk at plan time, and `explain`
    /// gives none for what the scan never read.
    pub fn unmeasured(&self, at: usize) -> bool {
        matches!(
            self.priced.get(at),
            Some(Priced::Unscanned | Priced::Partly)
        ) && self
            .plan
            .items
            .get(at)
            .is_some_and(|item| item.kind == "dir")
    }

    /// The refused items.
    pub fn refused_count(&self) -> usize {
        self.plan
            .items
            .iter()
            .filter(|item| item.action == "refused")
            .count()
    }

    /// Whether the plan may act ([`plan_acts`]).
    pub fn acts(&self, skip_refused: bool) -> bool {
        plan_acts(&self.plan, skip_refused)
    }

    /// The item the plan acts on that takes `dir` along, an absolute path of
    /// a directory: `dir` itself or one on the way to it, each link followed
    /// where it is met, by device and inode, so by any path. One at most, as
    /// no item lies inside another. What cannot be read of the way is left
    /// out.
    pub fn taking(&self, dir: &Path) -> Option<&PlanItem> {
        let idents = crate::live::descent(|| Way::to(dir)).kept();
        self.plan
            .items
            .iter()
            .zip(&self.idents)
            .find(|(item, ident)| item.action != "refused" && idents.contains(ident))
            .map(|(item, _)| item)
    }

    /// The items an act stopped before it reached
    /// ([`clean_execute_until`]): not refused, with no outcome.
    pub fn unreached_count(&self) -> usize {
        self.plan
            .items
            .iter()
            .filter(|item| item.action != "refused" && item.outcome.is_none())
            .count()
    }

    /// The items the plan would move or delete: those not refused.
    pub fn acting_count(&self) -> usize {
        self.plan
            .items
            .iter()
            .filter(|item| item.action != "refused")
            .count()
    }

    /// How the plan acts.
    pub fn method(&self) -> Method {
        self.method
    }

    /// Whether what the plan frees, its `total_frees_bytes`, lies within
    /// 1% of `expected` (`--expect-bytes`). A plan with an item whose
    /// figure is not known meets no figure: its total leaves that item out.
    pub fn meets(&self, expected: u64) -> bool {
        self.unread_count() == 0 && within_one_percent(self.plan.total_frees_bytes, expected)
    }

    /// [`Plan::refuse_unexpected_items`], with a figure for every item.
    pub fn refuse_unexpected(&mut self, expected: &[u64]) {
        let expected: Vec<Option<u64>> = expected.iter().copied().map(Some).collect();
        self.refuse_unexpected_items(&expected);
    }

    /// Refuses, with [`UNEXPECTED`], each item not refused already whose
    /// `frees_bytes` lies outside 1% of its own figure, or is not known, or
    /// is a directory no saved scan measured ([`Plan::unmeasured`]): its
    /// bytes come from the plan's own walk, not from the scan a figure is
    /// read from, so no figure is held to account by it. The plan's totals
    /// then count what is left.
    ///
    /// `expected` holds one entry for each item, in the plan's order, `None`
    /// for one given no figure, which is held to none. Any other number of
    /// them says nothing of which figure is whose: every item is refused.
    pub fn refuse_unexpected_items(&mut self, expected: &[Option<u64>]) {
        let paired = expected.len() == self.plan.items.len();
        let missed: Vec<bool> = (0..self.plan.items.len())
            .map(|at| match expected.get(at) {
                Some(None) if paired => false,
                Some(&Some(figure)) if paired => {
                    self.unmeasured(at)
                        || !self.plan.items[at]
                            .frees_bytes
                            .is_some_and(|frees| within_one_percent(frees, figure))
                }
                _ => true,
            })
            .collect();
        for (item, missed) in self.plan.items.iter_mut().zip(missed) {
            if missed && item.action != "refused" {
                item.action = "refused";
                item.reason = Some(UNEXPECTED);
            }
        }
        let (allocated, frees) = totals(&self.plan.items);
        self.plan.total_allocated_bytes = allocated;
        self.plan.total_frees_bytes = frees;
    }
}

/// The `reason` of an item [`Plan::refuse_unexpected_items`] refuses.
pub const UNEXPECTED: &str = "expectation_mismatch";

/// The most items whose figures [`Drift::message`] names.
const DRIFTED: usize = 3;

/// How what a plan frees changed between the plan shown and the plan made
/// again after the answer ([`Plan::drift`]): over the items that would act,
/// what they freed when shown and free now, `--expect-bytes` when given, and
/// each item whose figure moved, by its path, then and now (`None`: not
/// known). An item neither plan knows the figure of, as where part of it
/// cannot be read, counts in neither total: it is held by its bytes on disk,
/// those of it that the plan's walk reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Drift {
    /// What the items that would act freed in the plan shown, those whose
    /// figure is known.
    pub shown: u64,
    /// What they free now.
    pub now: u64,
    /// `--expect-bytes`, which the plan is held to when given.
    pub expected: Option<u64>,
    /// Each item whose figure moved: its path, then and now. An item neither
    /// plan knows the figure of has two entries: its figure, `None` twice,
    /// then its bytes on disk.
    pub items: Vec<(String, Option<u64>, Option<u64>)>,
}

impl Drift {
    /// The drift in words, each figure as `size` writes it, with why nothing
    /// was `moved` (moved, deleted): a sentence on what the plan frees, the
    /// totals, then the first items that changed and how many more did; and
    /// one on the items whose figure no plan knows, by their bytes on disk.
    /// Either is left out where nothing it speaks of moved.
    pub fn message(&self, size: &dyn Fn(u64) -> String, moved: &str) -> String {
        let (mut known, mut unknown) = (Vec::new(), Vec::new());
        let mut items = self.items.iter();
        while let Some(item) = items.next() {
            if let (_, None, None) = item {
                unknown.extend(items.next());
            } else {
                known.push(item);
            }
        }
        let held = match self.expected {
            Some(n) => format!("not within 1% of --expect-bytes {}", size(n)),
            None => "more than 1%".to_owned(),
        };
        let mut message = "while the question waited, ".to_owned();
        let frees = unknown.is_empty()
            || self.expected.is_some()
            || known
                .iter()
                .any(|(_, then, now)| then.is_none() || now.is_none())
            || !within_one_percent(self.now, self.shown);
        if frees {
            let _ = write!(
                message,
                "what the plan frees went from {} to {}, {held}, so nothing was {moved}",
                size(self.shown),
                size(self.now)
            );
            name_moved(&mut message, &known, size);
        }
        if !unknown.is_empty() {
            let whose = match unknown.len() {
                1 => "1 item whose freed bytes are not known changed".to_owned(),
                n => format!("{n} items whose freed bytes are not known changed"),
            };
            let _ = if frees {
                write!(
                    message,
                    ". The bytes on disk of {whose} by more than 1% too"
                )
            } else {
                write!(
                    message,
                    "the bytes on disk of {whose} by more than 1%, so nothing was {moved}"
                )
            };
            name_moved(&mut message, &unknown, size);
        }
        message
    }
}

/// Adds the first of `items`, entries of [`Drift::items`], to `message`,
/// each path with its figures then and now, and how many more there are.
fn name_moved(
    message: &mut String,
    items: &[&(String, Option<u64>, Option<u64>)],
    size: &dyn Fn(u64) -> String,
) {
    let figure = |bytes: Option<u64>| bytes.map_or_else(|| "not known".to_owned(), size);
    for (n, (path, then, now)) in items.iter().take(DRIFTED).enumerate() {
        let (then, now) = (figure(*then), figure(*now));
        let before = if n == 0 { ": " } else { "; " };
        let _ = write!(message, "{before}{path} from {then} to {now}");
    }
    let more = items.len().saturating_sub(DRIFTED);
    if more > 0 {
        let _ = write!(message, "; and {more} more");
    }
}

impl Plan {
    /// How `now`, this plan made again after the answer
    /// ([`clean_recheck_until`]), differs beyond what the run allows, if it
    /// does. Over the items `now` would act on (an item failed already, gone
    /// or refused since, moves nothing and counts nothing): with `expected`
    /// (`--expect-bytes`), what they free now must meet it, every figure
    /// known; without, it must lie within 1% of what they freed in this
    /// plan, and no item's figure may have become known or unknown since.
    /// What neither plan knows the figure of is held by its bytes on disk,
    /// as the plan's own walk met them, each such item within 1% of its own:
    /// counted as 0 it could grow by any amount unseen, and counted with the
    /// others it would hide what they gained, or they what it did.
    pub fn drift(&self, now: &Plan, expected: Option<u64>) -> Option<Drift> {
        let acting: Vec<(usize, &PlanItem, &PlanItem)> = (0..)
            .zip(self.plan.items.iter().zip(&now.plan.items))
            .filter(|(_, (_, item))| item.action != "refused" && item.error.is_none())
            .map(|(at, (then, now))| (at, then, now))
            .collect();
        let on_disk =
            |plan: &Plan, at: usize| plan.walked[at].unwrap_or(plan.plan.items[at].allocated_bytes);
        // `--expect-bytes` is held to the whole plan shown, whatever is
        // refused since.
        let shown: u64 = match expected {
            Some(_) => self.plan.total_frees_bytes,
            None => acting
                .iter()
                .filter_map(|(_, then, _)| then.frees_bytes)
                .sum(),
        };
        let total: u64 = acting.iter().filter_map(|(.., now)| now.frees_bytes).sum();
        // The entries of each item whose figure moved.
        let mut items = Vec::new();
        let mut known = true;
        let mut unread_held = true;
        for &(at, then, item) in &acting {
            let (was, is) = (then.frees_bytes, item.frees_bytes);
            known &= was.is_some() == is.is_some();
            let mut moved = |was, is| items.push((item.path.clone(), was, is));
            if was != is {
                moved(was, is);
            } else if is.is_none() {
                let (was, is) = (on_disk(self, at), on_disk(now, at));
                if !within_one_percent(is, was) {
                    unread_held = false;
                    moved(None, None);
                    moved(Some(was), Some(is));
                }
            }
        }
        let holds = match expected {
            Some(n) => {
                acting.iter().all(|(.., now)| now.frees_bytes.is_some())
                    && within_one_percent(total, n)
            }
            None => known && unread_held && within_one_percent(total, shown),
        };
        (!holds).then_some(Drift {
            shown,
            now: total,
            expected,
            items,
        })
    }
}

/// The plan's totals over the items it acts on: their bytes on disk and
/// what it frees (`frees_bytes`, 0 where it is not known).
fn totals(items: &[PlanItem]) -> (u64, u64) {
    let acting = items.iter().filter(|item| item.action != "refused");
    (
        acting.clone().map(|item| item.allocated_bytes).sum(),
        acting.map(|item| item.frees_bytes.unwrap_or(0)).sum(),
    )
}

/// Whether `bytes` lies within 1% of `expected`, either way, the bounds
/// included: `|bytes - expected| <= expected / 100`, in exact arithmetic.
pub fn within_one_percent(bytes: u64, expected: u64) -> bool {
    100 * u128::from(bytes.abs_diff(expected)) <= u128::from(expected)
}

/// What acting on a plan did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanOutcome {
    /// The items moved to the Trash.
    pub trashed_count: u64,
    /// Their bytes on disk.
    pub trashed_bytes: u64,
    /// The items deleted, each with everything under it.
    pub deleted_count: u64,
    /// The bytes on disk deleting freed: each inode whose last link went,
    /// and each directory, as `du` counts them; a deletion that failed part
    /// way counts what it removed.
    pub freed_bytes: u64,
    /// The items that could not be moved or deleted, or not wholly.
    pub failed_count: u64,
}

/// Whether `plan` may act: it holds an item to move or delete, and refuses
/// none, unless the run skips the refused ones (`--skip-refused`). One
/// refused item moves nothing: each front end asks this before it asks a
/// person, and acts on no plan of which it says false.
pub fn plan_acts(plan: &CleanPlan, skip_refused: bool) -> bool {
    let refused = |item: &PlanItem| item.action == "refused";
    plan.items.iter().any(|item| !refused(item))
        && (skip_refused || !plan.items.iter().any(refused))
}

/// The plan for `items` against `index`, the saved scan whose root they
/// should lie under, acting by `method`. A path that does not exist, that
/// cannot be read, or whose device and inode are not those of its handle,
/// fails the plan ([`CoreError::ScanNotFound`], [`CoreError::PathUnreadable`],
/// [`CoreError::PathChanged`]), as does an
/// item from a handle that has changed since the scan
/// ([`CoreError::PathChanged`]) and an item named twice or inside another
/// ([`CoreError::CleanOverlap`]): each fails the whole list, before
/// anything moves. So does a saved scan that is damaged where the plan reads
/// it, whatever else the plan found ([`CoreError::IndexCorrupt`]).
/// [`clean_execute`] then goes on past an item that fails.
pub fn clean_plan(
    items: &[CleanItem],
    index: &Index,
    q: &ExplainQuery<'_>,
    method: Method,
) -> Result<Plan, CoreError> {
    clean_plan_until(items, index, q, method, &Arc::default())
}

/// [`clean_plan`], stopped when `stop` is set: between items, within one
/// directory per walk worker, and at each row of the saved scan and each
/// group read for what the items free, it then fails
/// ([`CoreError::PlanStopped`]), so a plan a caller has given up on never
/// reads as made from a walk cut short, and ends soon after.
pub fn clean_plan_until(
    items: &[CleanItem],
    index: &Index,
    q: &ExplainQuery<'_>,
    method: Method,
    stop: &Arc<AtomicBool>,
) -> Result<Plan, CoreError> {
    crate::live::descent(|| planned(items, index, q, method, stop))
}

/// `shown`, the plan of `items` that a person answered, made again just
/// before it acts, stopped as [`clean_plan_until`] is. Each item `shown`
/// acts on whose path still holds the device and inode it saw is planned
/// again, with its figures as they are now; an item gone or replaced since
/// keeps its figures and fails as the act would fail it (`path_changed`),
/// and one the plan made again refuses keeps them and is refused in the plan
/// returned, with its `reason`, and with the error (`refused_path`) that
/// makes it one of the act's failures: neither moves, and the totals leave
/// the refused one out. [`Plan::drift`] says whether what the others free
/// now still answers the question; [`clean_execute`] acts on the plan
/// returned. The plan made again fails as [`clean_plan_until`] does: an item
/// from a handle that changed since the scan is [`CoreError::PathChanged`].
pub fn clean_recheck_until(
    shown: &Plan,
    items: &[CleanItem],
    index: &Index,
    q: &ExplainQuery<'_>,
    stop: &Arc<AtomicBool>,
) -> Result<Plan, CoreError> {
    crate::live::descent(|| rechecked(shown, items, index, q, stop))
}

/// [`clean_recheck_until`], in one descent.
fn rechecked(
    shown: &Plan,
    items: &[CleanItem],
    index: &Index,
    q: &ExplainQuery<'_>,
    stop: &Arc<AtomicBool>,
) -> Result<Plan, CoreError> {
    let mut now = shown.clone();
    let acting = |at: &usize| shown.plan.items[*at].action != "refused";
    let (still, gone): (Vec<usize>, Vec<usize>) = (0..shown.plan.items.len().min(items.len()))
        .filter(acting)
        .partition(|&at| {
            crate::live::stat(&items[at].path)
                .ok()
                .flatten()
                .is_some_and(|stat| stat.ident() == shown.idents[at])
        });
    let moved = match shown.method {
        Method::Trash => "moved",
        Method::Permanent => "deleted",
    };
    let again: Vec<CleanItem> = still.iter().map(|&at| items[at].clone()).collect();
    if !again.is_empty() {
        let made = planned(&again, index, q, shown.method, stop)?;
        for (k, &at) in still.iter().enumerate() {
            let item = &made.plan.items[k];
            now.in_scan[at] = made.in_scan[k];
            now.walked[at] = made.walked[k];
            if made.idents[k] != shown.idents[at] {
                now.plan.items[at].error = Some(changed(&item.path));
            } else if let Some(reason) = item.reason.filter(|_| item.action == "refused") {
                let now = &mut now.plan.items[at];
                now.action = "refused";
                now.reason = Some(reason);
                now.error = Some(refused_now(&item.path, reason, moved));
            } else {
                now.plan.items[at] = item.clone();
                now.priced[at] = made.priced[k];
            }
        }
    }
    for at in gone {
        let path = now.plan.items[at].path.clone();
        now.plan.items[at].error = Some(changed(&path));
    }
    let (allocated, frees) = totals(&now.plan.items);
    now.plan.total_allocated_bytes = allocated;
    now.plan.total_frees_bytes = frees;
    Ok(now)
}

/// The error of the item at `path` that the plan made again after the
/// answer refuses, for `reason`: it is not `moved`.
fn refused_now(path: &str, reason: &str, moved: &str) -> ErrorObject {
    refused_object(
        format!(
            "{path} is refused now ({}), as the plan was made again after the answer, so it was \
             not {moved}",
            reason.replace('_', " ")
        ),
        Some("Run duscope clean again to plan what is there now"),
    )
}

/// [`clean_plan_until`], in one descent: the plan, or why there is none. A
/// plan is refused when what it reads of the saved scan is damaged
/// ([`Index::failure`]), whatever else it found.
fn planned(
    items: &[CleanItem],
    index: &Index,
    q: &ExplainQuery<'_>,
    method: Method,
    stop: &Arc<AtomicBool>,
) -> Result<Plan, CoreError> {
    let made = made(items, index, q, method, stop);
    match index.failure() {
        Some(message) => Err(CoreError::IndexCorrupt {
            file: index.file().display().to_string(),
            message,
            budget_cut: index.budget_cut(),
        }),
        None => made,
    }
}

/// The plan [`planned`] answers with, where the saved scan could be read.
#[allow(clippy::too_many_lines)] // each item compared, then its figures
fn made(
    items: &[CleanItem],
    index: &Index,
    q: &ExplainQuery<'_>,
    method: Method,
    stop: &Arc<AtomicBool>,
) -> Result<Plan, CoreError> {
    // A read cut short by the stop (an MCP tool call's, crate::live::checked_until)
    // fails as the plan stopped, not as an entry that cannot be read.
    let stopped = |e| {
        if stop.load(Ordering::Relaxed) {
            CoreError::PlanStopped
        } else {
            e
        }
    };
    let mut founds = items
        .iter()
        .map(|item| read_item(item, method))
        .collect::<Result<Vec<_>, _>>()
        .map_err(stopped)?;
    overlap(items, &founds)?;
    let mut planned = Vec::with_capacity(items.len());
    let mut ids = Vec::with_capacity(items.len());
    let mut priced = Vec::with_capacity(items.len());
    let mut in_scan = Vec::with_capacity(items.len());
    let mut walked = Vec::with_capacity(items.len());
    let mut links_of = Vec::with_capacity(items.len());
    let mut unentered_bytes = Vec::with_capacity(items.len());
    let mut linked = HashSet::new();
    // What the scan's excludes left out, which no row holds.
    let rules = LeftOut::of(index);
    // The folders of the scan held to their rows for this plan alone: one
    // made again after the question reads them again.
    let mut held = HashSet::new();
    // Read once, after the scan has been asked for the first item: a plan
    // given up on from there has met a scan that cannot be read, and says so.
    let mut kept: Option<Kept> = None;
    for (item, found) in items.iter().zip(&mut founds) {
        if stop.load(Ordering::Relaxed) {
            return Err(CoreError::PlanStopped);
        }
        let stat = &found.stat;
        let below = index.below_root(&item.path);
        let under_root = below.is_some();
        let id = below.and_then(|rel| in_rows(index, &rel, stat.kind, &mut held, stop));
        found.left_out = rules
            .as_ref()
            .zip(id)
            .map(|(rules, id)| (Arc::clone(rules), index.path(id)));
        let kept = match &mut kept {
            Some(kept) => &*kept,
            none => none.insert(Kept::of(index, q.env).map_err(stopped)?),
        };
        let (reason, compared) = judged(item, found, index, (id, under_root), kept, method, stop)?;
        let Compared { from, walk, links } = compared;
        if from == Priced::Changed && item.handle.is_some() {
            return Err(CoreError::PathChanged(format!(
                "{} has changed since the saved scan its handle was read from: it is not what \
                 explain examined",
                item.path.display()
            )));
        }
        // Priced from the tree: kept out of the scan's figures, its id kept
        // for the refusal only.
        let from_scan = matches!(from, Priced::Scan | Priced::Partly);
        let mut facts = match id {
            Some(id) if from_scan => explain(index, id, q)?,
            _ => explain_stat(&item.path, stat, q),
        };
        // It holds the excluded directories under it, whose own blocks its
        // total leaves out.
        if let Some(id) = id.filter(|_| from_scan && stat.kind == Kind::Dir) {
            let excluded =
                excluded_bytes(index, id, index.node(id).last_id).map_err(|e| index.corrupt(&e))?;
            facts.allocated_bytes = facts.allocated_bytes.saturating_add(excluded);
        }
        if let Some(walk) = &walk
            && matches!(from, Priced::Unscanned | Priced::Changed)
        {
            facts.allocated_bytes = walk.allocated;
            facts.freeable_now_bytes = Some(walk.allocated);
            facts.freeable_kind = Some("upper_bound");
        }
        // Its other links may be in this plan, or gone: it frees its bytes
        // at most, and two links of one inode free them once.
        if from == Priced::Changed && stat.kind != Kind::Dir && stat.nlink > 1 {
            let first = linked.insert(stat.ident());
            facts.freeable_now_bytes = Some(if first { facts.allocated_bytes } else { 0 });
            facts.freeable_kind = Some("upper_bound");
        }
        if walk.as_ref().is_some_and(|walk| walk.failed) {
            facts.freeable_now_bytes = None;
            facts.freeable_kind = None;
        }
        planned.push(plan_item(&item.path, stat, &facts, reason, method));
        ids.push(id.filter(|_| from_scan));
        priced.push(from);
        in_scan.push(id.is_some());
        walked.push(walk.as_ref().map(|walk| walk.allocated));
        links_of.push(links);
        unentered_bytes.push(
            walk.filter(|_| from == Priced::Partly)
                .map_or(0, |walk| walk.unentered),
        );
    }
    if stop.load(Ordering::Relaxed) {
        return Err(CoreError::PlanStopped);
    }
    before_frees();
    plan_frees_held(index, &ids, Some(&links_of), &mut planned, &|| {
        stop.load(Ordering::Relaxed)
    })?;
    add_unentered(&mut planned, &unentered_bytes);
    let (total_allocated_bytes, total_frees_bytes) = totals(&planned);
    Ok(Plan {
        plan: CleanPlan {
            items: planned,
            total_allocated_bytes,
            total_frees_bytes,
            method: method.as_str(),
            confirmation_required: true,
        },
        method,
        idents: founds.iter().map(|found| found.stat.ident()).collect(),
        priced,
        in_scan,
        walked,
    })
}

/// The scan's id of an item at `rel`, components below the scan's root, which
/// the tree holds now as a `kind`; `None` where the scan has no row for it.
///
/// Such an item reads as made since the scan once the folder its path leaves
/// the scan in is held to its own row ([`Index::hold_entries`]): its entries
/// of the next name's kind, as the tree has it now. What was a folder in the
/// scan and is none now, or the reverse, is not looked for among those of the
/// other kind. `held` has the folders read already for this plan, and of
/// which kind: each is read once.
fn in_rows(
    index: &Index,
    rel: &[&[u8]],
    kind: Kind,
    held: &mut HashSet<(u32, bool)>,
    stop: &AtomicBool,
) -> Option<u32> {
    let found = index.search(rel.iter().copied());
    if let Err(Some((dir, n))) = found {
        let dirs = n + 1 < rel.len() || kind == Kind::Dir;
        if held.insert((dir, dirs)) {
            index.hold_entries(dir, dirs, stop);
        }
    }
    found.ok()
}

/// An item of a plan as [`read_item`] read it.
struct Found {
    /// The entry at the item's path, not following a final link: the
    /// item's facts where the scan has none, and what its rows are
    /// compared with.
    stat: EntryStat,
    /// Whether it is a mount point ([`CheckedDir::mount_point`]).
    mount_point: bool,
    /// For the Trash, whether it is a directory with a mount point in it, or
    /// one whose mounts the system cannot tell
    /// ([`CheckedDir::mount_point_under`]).
    holds_mount: bool,
    /// Whether its volume is mounted read-only ([`HeldRoot::read_only`],
    /// [`CheckedDir::read_only`]).
    read_only: bool,
    /// The device and inode of each directory above it, nearest first,
    /// where they can be read: what tells an item inside another.
    above: Vec<(u64, u64)>,
    /// What tells an item that is not a directory from every other
    /// ([`entry_key`]); `None` for a directory, which its device and inode
    /// tell.
    key: Option<EntryKey>,
    /// For an MCP tool call, a directory held open since it was read: the
    /// root of the walk that measures it. From a shell, [`hold`] opens it
    /// just before.
    held: Option<Arc<HeldRoot>>,
    /// The files the saved scan's excludes left out, and the item's path
    /// below the scan's root: what the walk that measures it holds the
    /// files under it to ([`LeftOut`]). `None` where the scan has no row
    /// for it, or its excludes left no file out.
    left_out: Option<(Arc<LeftOut>, Vec<u8>)>,
}

/// Reads `item` for its plan, and checks it against its handle's device and
/// inode: the one read of an item the plan makes before it measures it.
/// Through descriptors, for every caller: every directory on the way opened
/// without following a link ([`crate::live::stat_in_dir`]), so a directory
/// swapped for a link since the path was resolved fails the plan
/// ([`CoreError::PathChanged`]) and never puts what the link leads to in it
/// (P5-SEC-10). Nothing of the item is read by path after: whether it is a
/// mount point is read through its directory's descriptor, whether one lies
/// in it from that directory's path as the system gives it now, whether its
/// volume is read-only by `fstatvfs`, and each directory above it through
/// the plan's descent. The item is judged by that read alone.
///
/// For an MCP tool call ([`crate::live::checked`]) a directory is held open
/// as well ([`crate::live::hold_in`], within the call's share of the
/// descriptor limit) from the directory the entry was read in, so that the
/// walk that measures it reads the directory checked, whatever its path
/// leads to by then (P5-SEC-07). A plan from a shell, which may name any
/// number of them, holds each only while it measures it ([`hold`]).
fn read_item(item: &CleanItem, method: Method) -> Result<Found, CoreError> {
    let (stat, dir) = read_entry(item)?;
    if item.handle.is_some_and(|signed| signed != stat.ident()) {
        return Err(replaced(item));
    }
    let key = match dir.as_deref().zip(item.path.file_name()) {
        Some((dir, name)) if stat.kind != Kind::Dir => Some(entry_key(&stat, dir, name).map_err(
            |source| CoreError::PathUnreadable {
                path: item.path.clone(),
                source,
            },
        )?),
        _ => None,
    };
    // `/` has no directory: it is refused as the root, and never held.
    let in_dir = dir.as_deref().zip(item.path.file_name());
    let held = match in_dir {
        Some((dir, name)) if stat.kind == Kind::Dir && crate::live::is_checked() => {
            Some(hold_as(item, &stat, dir, name)?)
        }
        // A path that ends in no name, which is not a plan's.
        None if item.path.parent().is_some() => return Err(replaced(item)),
        _ => None,
    };
    let mount_point = in_dir.is_some_and(|(dir, name)| dir.mount_point(name, &stat));
    let holds_mount = method == Method::Trash
        && stat.kind == Kind::Dir
        && in_dir.is_some_and(|(dir, name)| !matches!(dir.mount_point_under(name), Ok(None)));
    let read_only = match (&held, in_dir) {
        (Some(held), _) => held.read_only(),
        (None, Some((dir, _))) => dir.read_only(),
        (None, None) => Ok(false),
    };
    after_read();
    Ok(Found {
        stat,
        mount_point,
        holds_mount,
        read_only: read_only.unwrap_or(false),
        above: item
            .path
            .ancestors()
            .skip(1)
            .filter_map(|dir| crate::live::stat(dir).ok().flatten())
            .map(|stat| stat.ident())
            .collect(),
        key,
        held,
        left_out: None,
    })
}

/// What tells one entry that is not a directory from another, whatever the
/// paths that lead to them: the device and inode of the directory holding
/// it, its own, and, for an inode with other links, its name there.
type EntryKey = ((u64, u64), (u64, u64), Option<Vec<u8>>);

/// The [`EntryKey`] of `name` in `dir`, found as `stat`. An inode with one
/// link is one entry by whatever name it is reached; one with more may have
/// two in `dir`, each an item of its own, told apart by their names as the
/// directory holds them ([`CheckedDir::lookup`]), folded to one form and one
/// case: a name in another case is the same link where the volume compares
/// names so, which is not asked of each directory. So two links in one
/// directory are taken for one where their names differ in case or form
/// alone, or where the directory gives neither name.
///
/// # Errors
///
/// The read's, of the directory itself.
fn entry_key(stat: &EntryStat, dir: &CheckedDir, name: &OsStr) -> std::io::Result<EntryKey> {
    let stored = (stat.nlink > 1)
        .then(|| dir.lookup(name).ok())
        .flatten()
        .map(|(_, stored)| match stored.to_str() {
            Some(text) => {
                let folded: String = text.nfc().flat_map(char::to_lowercase).collect();
                folded.into_bytes()
            }
            None => stored.as_bytes().to_ascii_lowercase(),
        });
    Ok((dir.ident()?, stat.ident(), stored))
}

/// The entry at `item`'s path, and the directory holding it, with no link
/// followed on the way: nothing there is [`CoreError::ScanNotFound`]; a
/// stat refused or failed otherwise, [`CoreError::PathUnreadable`], which
/// answers as any path the command names does.
fn read_entry(item: &CleanItem) -> Result<InDir, CoreError> {
    match crate::live::stat_in_dir(&item.path) {
        Ok(Some(found)) => Ok(found),
        Ok(None) => Err(CoreError::ScanNotFound(format!(
            "{} does not exist",
            item.path.display()
        ))),
        Err(Unread::Changed { at }) => Err(CoreError::PathChanged(format!(
            "{} is no longer the path it was: a symbolic link or a file stands in the place of \
             {}, a directory",
            item.path.display(),
            at.display()
        ))),
        Err(Unread::Io { source, .. }) => Err(CoreError::PathUnreadable {
            path: item.path.clone(),
            source,
        }),
    }
}

/// The plan's error for `item`, replaced since its handle was made, or since
/// the plan read it.
fn replaced(item: &CleanItem) -> CoreError {
    CoreError::PathChanged(if item.handle.is_some() {
        format!(
            "{} is not the entry its handle names: it has been replaced since explain read it",
            item.path.display()
        )
    } else {
        format!(
            "{} was replaced while it was being planned",
            item.path.display()
        )
    })
}

/// `name` in `dir`, the directory `item` names, held open while it is still
/// the entry read as `stat`. One gone, no longer a directory or another one
/// was replaced; any other failure says why ([`CoreError::PlanHold`]).
fn hold_as(
    item: &CleanItem,
    stat: &EntryStat,
    dir: &CheckedDir,
    name: &OsStr,
) -> Result<Arc<HeldRoot>, CoreError> {
    let unheld = |source: std::io::Error| {
        if source.kind() == std::io::ErrorKind::NotFound {
            replaced(item)
        } else {
            CoreError::PlanHold {
                path: item.path.display().to_string(),
                source,
            }
        }
    };
    let held = crate::live::hold_in(dir, name).map_err(unheld)?;
    match held.stat() {
        Ok(now) if held.is_dir() && now.ident() == stat.ident() => Ok(held),
        Ok(_) => Err(replaced(item)),
        Err(source) => Err(unheld(source)),
    }
}

/// The directory `item` names, found as `found`, to walk it: held since it
/// was read, or from a shell held now, through descriptors as it was read.
/// `None` for one this process may not read, which has no figure.
fn hold(item: &CleanItem, found: &Found) -> Result<Option<Arc<HeldRoot>>, CoreError> {
    if let Some(held) = &found.held {
        return Ok(Some(Arc::clone(held)));
    }
    let (_, dir) = read_entry(item)?;
    let Some((dir, name)) = dir.as_deref().zip(item.path.file_name()) else {
        return Err(replaced(item));
    };
    match hold_as(item, &found.stat, dir, name) {
        Ok(held) => Ok(Some(held)),
        Err(CoreError::PlanHold { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// What a test does to the tree once the plan has read an item, before it
/// reads the directories above it ([`tests::AFTER_READ`]).
#[cfg(test)]
fn after_read() {
    if let Some(change) = tests::AFTER_READ.with(|hook| hook.borrow_mut().take()) {
        change();
    }
}

#[cfg(not(test))]
fn after_read() {}

/// What a test does once the plan has measured every item, as it starts to
/// read what they free ([`tests::BEFORE_FREES`]).
#[cfg(test)]
fn before_frees() {
    if let Some(then) = tests::BEFORE_FREES.with(|hook| hook.borrow_mut().take()) {
        then();
    }
}

#[cfg(not(test))]
fn before_frees() {}

/// Why `item`, found as `found`, is refused, if it is, where its figures
/// come from, with the walk that measured it, if one did ([`Compared`]). `id`
/// is its entry in `index`, and `under_root` whether the scan's root holds
/// it.
fn judged(
    item: &CleanItem,
    found: &Found,
    index: &Index,
    (id, under_root): (Option<u32>, bool),
    kept: &Kept,
    method: Method,
    stop: &Arc<AtomicBool>,
) -> Result<(Option<&'static str>, Compared), CoreError> {
    let reason = refusal(&item.path, found, index, (id, under_root), kept)?;
    let is_dir = found.stat.kind == Kind::Dir;
    let compared = match id {
        // Made since the scan: a directory with what is under it, not its
        // inode alone.
        None if under_root && is_dir => Compared::of(
            Priced::Unscanned,
            Some(measured(item, found, None, kept, stop)?),
        ),
        None => Compared::of(Priced::Unscanned, None),
        // A refused item moves nothing: the scan's figures stand.
        Some(_) if reason.is_some() => Compared::of(Priced::Scan, None),
        Some(id) => compared(index, id, item, found, kept, stop)?,
    };
    // Refused for what the walk met: its figures move nothing, and the scan's
    // stand where it has a row.
    let met = compared.walk.filter(|_| reason.is_none());
    let refused = |reason, compared| match id {
        Some(_) => (reason, Compared::of(Priced::Scan, None)),
        None => (reason, compared),
    };
    Ok(match met {
        // A mount the mount table missed: by another spelling of its path,
        // say. Refused as one the table lists.
        Some(met) if method == Method::Trash && met.mount => refused(Some("mount_point"), compared),
        // A folder no plan moves, under another name than those on the way
        // to it: a bind mount's source, say. Refused as an item on the way
        // is.
        Some(met) if met.holds.is_some() => refused(met.holds, compared),
        // A folder with more than one hard link, the item or one under it:
        // its other links keep it, so the Trash frees nothing of it, and a
        // deletion, which empties it before it unlinks it, would empty it
        // under every link. Refused by either method.
        Some(met) if met.linked => refused(Some("hard_linked_folder"), compared),
        _ => (reason, compared),
    })
}

/// Adds to each item the bytes a walk found under the directories the scan
/// did not enter: they go with it, and are what deleting it frees beyond the
/// scan's figures, at most (a link between the two parts counts twice).
fn add_unentered(planned: &mut [PlanItem], unentered: &[u64]) {
    for (item, &bytes) in planned.iter_mut().zip(unentered) {
        if bytes > 0 {
            item.allocated_bytes = item.allocated_bytes.saturating_add(bytes);
            if let Some(frees) = &mut item.frees_bytes {
                *frees = frees.saturating_add(bytes);
                item.frees_kind = Some("upper_bound");
            }
        }
    }
}

/// The files with more than one link that an item's rows hold, in id order:
/// each one's id and its row's link count.
type Links = Vec<(u32, u32)>;

/// An item compared with what the saved scan holds of it.
struct Compared {
    /// Where its figures come from.
    from: Priced,
    /// The walk that measured it, if one did.
    walk: Option<Walked>,
    /// Its files with more than one link, where its rows were read.
    links: Links,
}

impl Compared {
    /// An item whose rows were not read.
    fn of(from: Priced, walk: Option<Walked>) -> Compared {
        Compared {
            from,
            walk,
            links: Links::new(),
        }
    }
}

/// Whether the indexed entry `id`, found at `item`'s path as `found`, is still
/// what the scan saw, and the walk that prices it where the scan's figures
/// do not cover it. A file (any entry not a directory) is compared with its
/// row: its kind, modification and change times, apparent and allocated
/// size and links. A directory is walked, and what lies under it on its
/// volume compared with its rows: how many files and directories, their
/// apparent and allocated bytes (each link and clone member as the rows
/// count it, in full) and the newest modification and change times, what
/// lies under a directory the scan listed without entering, and each file
/// the scan's excludes left out ([`LeftOut`]), left out of both; a
/// directory the scan did not enter itself has no rows to compare with. An entry whose kind changed has changed. A false difference costs
/// an `upper_bound` and a warning; a missed one is a stale figure.
fn compared(
    index: &Index,
    id: u32,
    item: &CleanItem,
    found: &Found,
    kept: &Kept,
    stop: &Arc<AtomicBool>,
) -> Result<Compared, CoreError> {
    let stat = &found.stat;
    let is_dir = stat.kind == Kind::Dir;
    let node = index.node(id);
    if node.is_dir() != is_dir {
        let walk = is_dir
            .then(|| measured(item, found, None, kept, stop))
            .transpose()?;
        return Ok(Compared::of(Priced::Changed, walk));
    }
    if !node.is_dir() {
        // As the walk reads them: devices, sockets and pipes hold no
        // blocks of their own.
        let allocated = if kind_of(stat) == "other" {
            0
        } else {
            stat.blocks.saturating_mul(512)
        };
        let same = kind_name(node.kind) == kind_of(stat)
            && node.mtime_ns == stat.mtime_ns
            && node.ctime_ns == stat.ctime_ns
            && node.apparent == stat.size
            && node.allocated == allocated
            && u64::from(node.nlink) == stat.nlink;
        let from = if same { Priced::Scan } else { Priced::Changed };
        let link = (node.nlink > 1).then_some((id, node.nlink));
        return Ok(Compared {
            links: link.into_iter().collect(),
            ..Compared::of(from, None)
        });
    }
    if !index.entered(id) {
        let walk = measured(item, found, None, kept, stop)?;
        return Ok(Compared::of(Priced::Unscanned, Some(walk)));
    }
    // Its rows are read as one range: held to the layout first.
    index.held_subtree(id)?;
    let skipped = unentered(index, id, node.last_id)?;
    let ways = (!skipped.is_empty()).then(|| Ways::in_scan(index, id, &skipped));
    let walk = measured(item, found, ways.as_ref(), kept, stop)?;
    let (tally, links) = tallied(index, id, node.last_id, &skipped)?;
    let as_read = |from| Compared {
        links,
        ..Compared::of(from, Some(walk))
    };
    if walk.tally != tally {
        return Ok(as_read(Priced::Changed));
    }
    // Rows under a directory the walk left out (one whose read failed part
    // way holds what it read before) were compared with nothing: the stored
    // totals that count them do not price the directory, the walk does.
    if skipped.iter().any(|dir| dir.last > dir.id) {
        return Ok(as_read(Priced::Unscanned));
    }
    // Priced from the scan, at the directory's stored totals: held to the
    // rows the walk was just compared with, so that a file whose rows match
    // the tree cannot price it at another figure.
    crate::check::hold_totals(index, id).map_err(|e| index.corrupt(&e))?;
    if walk.failed || walk.unentered > 0 {
        Ok(as_read(Priced::Partly))
    } else {
        // Priced from the scan: the walk is kept for what it met that
        // refuses the item.
        Ok(as_read(Priced::Scan))
    }
}

/// The kind of entry `stat` describes, by its name in the plan and the
/// index: `dir`, `file`, `symlink` or `other`.
fn kind_of(stat: &EntryStat) -> &'static str {
    match stat.kind {
        Kind::Dir => "dir",
        Kind::File => "file",
        Kind::Symlink => "symlink",
        _ => "other",
    }
}

/// What a walk and a subtree's rows are compared by: how many files (every
/// entry not a directory) and directories, the directory itself included,
/// their apparent and allocated bytes, the newest modification and change
/// times, and the sum of the change times. Each entry counts in full: a
/// later link and a clone member hold their bytes in their rows as they do
/// in a walk, whichever member the scan charged them to.
///
/// The sum sees a change the newest time hides: one under an entry whose
/// change time lies in the future (a clock set back, a volume whose change
/// time is its modification time). It is kept as whole seconds and the
/// nanoseconds past them, summed apart in 64 bits, so neither overflows on
/// a tree of up to a billion entries, whatever their times: a time held in
/// 64 bits of nanoseconds is under 2^63 / 10^9 whole seconds either way of
/// 1970, and its nanoseconds past the second are under 10^9.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Tally {
    files: u64,
    dirs: u64,
    apparent: u64,
    allocated: u64,
    max_mtime_ns: i64,
    max_ctime_ns: i64,
    ctime_secs: i64,
    ctime_nanos: i64,
}

impl Tally {
    /// The tally of nothing.
    fn new() -> Tally {
        Tally {
            files: 0,
            dirs: 0,
            apparent: 0,
            allocated: 0,
            max_mtime_ns: i64::MIN,
            max_ctime_ns: i64::MIN,
            ctime_secs: 0,
            ctime_nanos: 0,
        }
    }

    /// Adds a change time, in Unix nanoseconds, to the sum: its whole
    /// seconds and the nanoseconds past them, as the index's rows are summed
    /// (integer `/` and `%` in SQL, truncating toward zero, as Rust's do).
    fn add_ctime(&mut self, ctime_ns: i64) {
        self.ctime_secs = self.ctime_secs.saturating_add(ctime_ns / NANOS);
        self.ctime_nanos = self.ctime_nanos.saturating_add(ctime_ns % NANOS);
    }
}

/// Nanoseconds in a second.
const NANOS: i64 = 1_000_000_000;

/// The tally of the rows `id..=last` of `index`, the directory `id` and
/// everything the scan recorded under it, but for what lies under each of
/// the directories in `skipped` (in id order): a directory whose reading
/// failed part way holds what was read before, which a walk leaves out
/// with the rest. The rows are read in one pass over both tables, every
/// id from `id` to `last` held ([`Pass`]), so that a read a damaged page
/// ends early fails, never tallies part of them; each range's sums are
/// those its SQL aggregates made, a sum past 2^63 - 1 failing as SQL's. The
/// pass gives as well the files it tallied that have more than one link.
fn tallied(
    index: &Index,
    id: u32,
    last: u32,
    skipped: &[Unentered],
) -> Result<(Tally, Links), CoreError> {
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    // The ranges of ids to count: `id..=last` without each skipped
    // directory's `dir + 1..=last`, a range inside another counted once.
    let mut ranges = Vec::new();
    let mut from = id;
    for dir in skipped {
        if dir.id >= from && dir.last > dir.id {
            ranges.push((from, dir.id));
            from = dir.last.saturating_add(1);
        }
    }
    if from <= last {
        ranges.push((from, last));
    }
    // Each range's sums in each table, files first, from one pass.
    let mut sums = vec![[Sums::default(); 2]; ranges.len()];
    let db = index.db();
    let read = |columns: &str, table: &str| {
        db.prepare(&format!(
            "SELECT {columns}, apparent, allocated, mtime, ctime FROM {table} \
             WHERE id BETWEEN ?1 AND ?2 ORDER BY id"
        ))
    };
    let mut dirs = read("id, parent_id, files_end, last_id", "dirs").map_err(corrupt)?;
    let mut files = read("id, parent_id, nlink", "files").map_err(corrupt)?;
    // Each row's id, figures and link count, the columns after where it
    // lies.
    let row_of = |at: Placed, row: &rusqlite::Row<'_>, table: &str, from: usize| {
        let figures: Row = (
            row.get(from)?,
            row.get(from + 1)?,
            row.get(from + 2)?,
            row.get(from + 3)?,
        );
        let id = at.id;
        own_size(table, id, "apparent", figures.0)?;
        own_size(table, id, "allocated", figures.1)?;
        let nlink: Option<u32> = match at.dir {
            Some(_) => None,
            None => row.get(2)?,
        };
        Ok((at, (id, figures, nlink)))
    };
    let dirs = dirs
        .query_map([id, last], |row| row_of(dir_at(row)?, row, "dirs", 4))
        .map_err(corrupt)?;
    let files = files
        .query_map([id, last], |row| row_of(file_at(row)?, row, "files", 3))
        .map_err(corrupt)?;
    let mut links = Links::new();
    let mut at = 0;
    for row in Pass::new(index, id, last, dirs, files).map_err(corrupt)? {
        let (table, (row_id, row, nlink)) = match row.map_err(corrupt)? {
            Held::Dir(row) => (1, row),
            Held::File(row) => (0, row),
        };
        while ranges.get(at).is_some_and(|&(_, end)| end < row_id) {
            at += 1;
        }
        if let Some(&(first, _)) = ranges.get(at)
            && first <= row_id
        {
            sums[at][table].add(row).map_err(corrupt)?;
            links.extend(nlink.filter(|&n| n > 1).map(|n| (row_id, n)));
        }
    }
    let mut tally = Tally::new();
    for table in 0..2 {
        for range in &sums {
            let Sums {
                n,
                apparent,
                allocated,
                newest,
                changed,
                secs,
                nanos,
            } = range[table];
            if table == 0 {
                tally.files += n;
            } else {
                tally.dirs += n;
            }
            tally.apparent = tally
                .apparent
                .saturating_add(u64::try_from(apparent).unwrap_or(0));
            tally.allocated = tally
                .allocated
                .saturating_add(u64::try_from(allocated).unwrap_or(0));
            tally.max_mtime_ns = tally.max_mtime_ns.max(newest.unwrap_or(i64::MIN));
            tally.max_ctime_ns = tally.max_ctime_ns.max(changed.unwrap_or(i64::MIN));
            tally.ctime_secs = tally.ctime_secs.saturating_add(secs);
            tally.ctime_nanos = tally.ctime_nanos.saturating_add(nanos);
        }
    }
    Ok((tally, links))
}

/// The tally [`tallied`] makes, alone.
#[cfg(test)]
fn rows(index: &Index, id: u32, last: u32, skipped: &[Unentered]) -> Result<Tally, CoreError> {
    tallied(index, id, last, skipped).map(|(tally, _)| tally)
}

/// A row's apparent and allocated bytes, modification and change times.
type Row = (i64, i64, Option<i64>, Option<i64>);

/// The sums [`tallied`] makes of a range of one table's rows, as SQL's
/// aggregates made them: their count, their apparent and allocated bytes,
/// their newest modification and change times, and their change times'
/// whole seconds and nanoseconds past them.
#[derive(Debug, Clone, Copy, Default)]
struct Sums {
    n: u64,
    apparent: i64,
    allocated: i64,
    newest: Option<i64>,
    changed: Option<i64>,
    secs: i64,
    nanos: i64,
}

impl Sums {
    /// Adds a row.
    fn add(&mut self, (apparent, allocated, mtime, ctime): Row) -> rusqlite::Result<()> {
        self.n += 1;
        self.apparent = sum(self.apparent, apparent)?;
        self.allocated = sum(self.allocated, allocated)?;
        self.newest = self.newest.max(mtime);
        self.changed = self.changed.max(ctime);
        if let Some(ctime) = ctime {
            self.secs = sum(self.secs, ctime / NANOS)?;
            self.nanos = sum(self.nanos, ctime % NANOS)?;
        }
        Ok(())
    }
}

/// A directory under a planned one that the scan listed without entering.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Unentered {
    /// Its id.
    id: u32,
    /// The last id under it.
    last: u32,
}

/// The directories under `id` (to `last`) the scan listed without entering
/// them (an exclude, a cache rule, a container, an unreadable directory, a
/// mount it did not cross, an automount point it did not mount), in id
/// order: the scan holds nothing under them to compare a walk with.
fn unentered(index: &Index, id: u32, last: u32) -> Result<Vec<Unentered>, CoreError> {
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    let mut stmt = index
        .db()
        .prepare(
            "SELECT id, last_id FROM dirs WHERE id > ?1 AND id <= ?2 \
             AND (flags & ?3 != 0 OR errors IS NOT NULL) ORDER BY id",
        )
        .map_err(corrupt)?;
    let skipped = EXCLUDED | EXCLUDED_CACHE | Flags::MOUNT_ROOT.bits() | FIRMLINK | AUTOMOUNT;
    let candidates: Vec<(u32, u32)> = stmt
        .query_map([id, last, skipped], |row| Ok((row.get(0)?, row.get(1)?)))
        .map_err(corrupt)?
        .collect::<Result<_, _>>()
        .map_err(corrupt)?;
    Ok(candidates
        .into_iter()
        .filter(|&(dir, _)| !index.entered(dir))
        .map(|(id, last)| Unentered { id, last })
        .collect())
}

/// What the subdirectories of a directory of the scan lead to, by name:
/// each that leads to a directory the scan did not enter, its id, or
/// `None` when it is one.
type Next = HashMap<Vec<u8>, Option<u32>>;

/// The ways from a walk's root to the directories under it that the scan
/// listed without entering, read from the scan as the walk goes: a
/// directory of the walk reached by them is known by its id in the scan,
/// and its subdirectories by their names.
struct Ways<'a> {
    /// The scan's id of the walk's root.
    root: u32,
    /// The subdirectories of the scan's directory `id` that lead on.
    next: Box<dyn Fn(u32) -> Next + 'a>,
}

impl<'a> Ways<'a> {
    /// The ways in `index` from directory `id` to `skipped`, the
    /// directories under it the scan did not enter, in id order: a
    /// subdirectory leads to one when its ids hold one's.
    fn in_scan(index: &'a Index, id: u32, skipped: &'a [Unentered]) -> Ways<'a> {
        let next = move |at: u32| {
            let mut next = Next::new();
            for (dir, last) in index.child_dirs(at) {
                let first = skipped.partition_point(|u| u.id < dir);
                let Some(inside) = skipped.get(first).filter(|u| u.id <= last) else {
                    continue;
                };
                let step = (inside.id != dir).then_some(dir);
                // Of two subdirectories of one name, which only a damaged
                // scan holds, the one not entered.
                next.entry(index.name(dir).into_owned())
                    .and_modify(|was| *was = was.and(step))
                    .or_insert(step);
            }
            next
        };
        Ways {
            root: id,
            next: Box::new(next),
        }
    }
}

/// Fails when an item is named twice, or lies inside another item: the
/// other would move it, and its bytes would count twice. A directory is
/// known by its device and inode, so another path to it (a firmlink, a name
/// in another case) is the same item; anything else by the directory it is
/// in and its entry there ([`entry_key`]), so another path to it is the
/// same item, and another hard link of it is another.
fn overlap(items: &[CleanItem], founds: &[Found]) -> Result<(), CoreError> {
    let mut dirs: HashMap<(u64, u64), &Path> = HashMap::new();
    let mut others: HashMap<&EntryKey, &Path> = HashMap::new();
    let mut paths: HashSet<&Path> = HashSet::new();
    for (item, found) in items.iter().zip(founds) {
        let path = item.path.as_path();
        let first = if paths.insert(path) {
            match &found.key {
                Some(key) => others.insert(key, path),
                None if found.stat.kind == Kind::Dir => dirs.insert(found.stat.ident(), path),
                None => None,
            }
        } else {
            Some(path)
        };
        if let Some(first) = first {
            return Err(CoreError::CleanOverlap(if first == path {
                format!("{} is named twice", path.display())
            } else {
                format!(
                    "{} and {} are one {}",
                    first.display(),
                    path.display(),
                    if found.stat.kind == Kind::Dir {
                        "directory"
                    } else {
                        "file"
                    }
                )
            }));
        }
    }
    for (item, found) in items.iter().zip(founds) {
        for ident in &found.above {
            if let Some(outer) = dirs.get(ident) {
                return Err(CoreError::CleanOverlap(format!(
                    "{} lies inside {}, which the plan moves already",
                    item.path.display(),
                    outer.display()
                )));
            }
        }
    }
    Ok(())
}

/// What a walk of a directory found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Walked {
    /// The bytes on disk of the directory and what is under it on its
    /// volume, each inode once: what the plan prices it at.
    allocated: u64,
    /// Those of them under the directories it was told the scan did not
    /// enter, and in the files the scan's excludes left out: what no row
    /// of the scan holds.
    unentered: u64,
    /// What it is compared with the scan's rows by, what lies under the
    /// directories it was told the scan did not enter and the files its
    /// excludes left out left out.
    tally: Tally,
    /// Whether something could not be read: a directory, an entry, or the
    /// walk itself. Its bytes then say nothing of what was missed.
    failed: bool,
    /// Whether it met a mount under the directory, which it does not enter:
    /// another volume, or a bind mount where the system tells one.
    mount: bool,
    /// Whether it met a folder with more than one hard link, the directory
    /// itself or one under it, as Time Machine makes on an HFS+ disk.
    linked: bool,
    /// Why no plan moves a folder it met, the directory itself or one under
    /// it ([`Kept::holds`]); `None` where it met none such.
    holds: Option<&'static str>,
    /// The most directories it kept at once, to find the unentered ones and
    /// leave out what lies under them.
    #[cfg(test)]
    kept_peak: usize,
}

/// The options of [`walked_by`]'s walk: one volume, clones not read,
/// stopped by `stop`, reading `held`, the item held open.
fn walk_options(stop: &Arc<AtomicBool>, held: Option<&Arc<HeldRoot>>) -> WalkOptions {
    WalkOptions {
        one_file_system: true,
        clones: false,
        cancel: Arc::clone(stop),
        held_root: held.cloned(),
        ..WalkOptions::default()
    }
}

/// Walks the directory `item` names, found as `found`, held open for it
/// ([`hold`]), as [`walked_by`] does. One this process may not read fails as
/// a walk that reads the directory and nothing in it.
fn measured(
    item: &CleanItem,
    found: &Found,
    ways: Option<&Ways<'_>>,
    kept: &Kept,
    stop: &Arc<AtomicBool>,
) -> Result<Walked, CoreError> {
    if let Some(held) = hold(item, found)? {
        let rules = found.left_out.as_ref();
        return Ok(walked_by(&item.path, ways, rules, kept, stop, Some(&held)));
    }
    let stat = &found.stat;
    let allocated = stat.blocks.saturating_mul(512);
    let mut tally = Tally {
        dirs: 1,
        apparent: stat.size,
        allocated,
        max_mtime_ns: stat.mtime_ns,
        max_ctime_ns: stat.ctime_ns,
        ..Tally::new()
    };
    tally.add_ctime(stat.ctime_ns);
    Ok(Walked {
        allocated,
        unentered: 0,
        tally,
        failed: true,
        mount: false,
        linked: false,
        holds: None,
        #[cfg(test)]
        kept_peak: 0,
    })
}

/// The directories a walk of [`walked_by`] has met under the scan's rules,
/// as the walk itself holds them: each by its parent's id and its name,
/// kept while the walk has yet to close it or it holds a directory kept,
/// since the walk may read a subdirectory after it closes the directory
/// that listed it. A file's path below the scan's root is built only to
/// match it, in one buffer, which holds the path of the directory whose
/// file was matched last and moves to the next by the steps between the
/// two: a walk down a chain builds each level's path from the one above,
/// and a directory of many files its own once, not once a file.
struct Rels<'a> {
    /// The walk root's path below the scan's root.
    root: &'a [u8],
    /// The walk root's id, once its entry is met.
    top: Option<DirId>,
    dirs: HashMap<DirId, Rel>,
    /// The path below the scan's root of `at`, `/`-separated.
    path: Vec<u8>,
    /// The directory whose path `path` holds, one kept; `None` before a
    /// file is matched, and once the directories on its way are not kept.
    at: Option<DirId>,
    /// The directories `path` goes down through on its way to the next,
    /// deepest first: a buffer kept from one move to the next.
    steps: Vec<DirId>,
}

/// A directory [`Rels`] keeps.
struct Rel {
    parent: DirId,
    name: duscope_walk::NameRef,
    /// Its depth below the walk's root.
    depth: u32,
    /// How many of the directories kept it holds.
    below: u32,
    /// Whether the walk has yet to close it.
    open: bool,
}

impl<'a> Rels<'a> {
    /// No directory met yet, under a walk whose root is at `root` below
    /// the scan's root.
    fn new(root: &'a [u8]) -> Rels<'a> {
        Rels {
            root,
            top: None,
            dirs: HashMap::new(),
            path: Vec::new(),
            at: None,
            steps: Vec::new(),
        }
    }

    /// Whether `entry` is a file that `matches`, asked of its path below
    /// the scan's root, says the scan left out. A directory in one kept is
    /// kept; an entry in no directory kept is not left out.
    fn left_out(&mut self, entry: &Entry, matches: impl FnOnce(&[u8]) -> bool) -> bool {
        // The walk's root is its own parent.
        if entry.dir == Some(entry.parent) {
            self.top = Some(entry.parent);
            let root = Rel {
                parent: entry.parent,
                name: duscope_walk::NameRef::new(b""),
                depth: 0,
                below: 0,
                open: true,
            };
            self.dirs.insert(entry.parent, root);
            return false;
        }
        let Some(up) = self.dirs.get_mut(&entry.parent) else {
            return false;
        };
        if entry.kind == Kind::Dir {
            if let Some(dir) = entry.dir {
                up.below = up.below.saturating_add(1);
                let rel = Rel {
                    parent: entry.parent,
                    name: entry.name.clone(),
                    depth: up.depth.saturating_add(1),
                    below: 0,
                    open: true,
                };
                self.dirs.insert(dir, rel);
            }
            return false;
        }
        if !self.reach(entry.parent) {
            return false;
        }
        let len = self.path.len();
        joined(&mut self.path, entry.name.as_bytes());
        let left_out = matches(&self.path);
        self.path.truncate(len);
        left_out
    }

    /// Moves `path` to the path of `to`, a directory kept: up from `at` to
    /// the directory the two share, then down. `false` where a directory on
    /// the way is not kept, which a walk's order of events never leaves.
    fn reach(&mut self, to: DirId) -> bool {
        if self.at == Some(to) {
            return true;
        }
        let Some(mut from) = self.at.or(self.top) else {
            return false;
        };
        if self.at.is_none() {
            self.path.clear();
            self.path.extend_from_slice(self.root);
        }
        self.at = None;
        self.steps.clear();
        let mut down = to;
        while from != down {
            let (Some(f), Some(d)) = (self.dirs.get(&from), self.dirs.get(&down)) else {
                return false;
            };
            if f.depth >= d.depth {
                if f.depth == 0 {
                    return false;
                }
                cut(&mut self.path, f.name.as_bytes());
                from = f.parent;
            } else {
                self.steps.push(down);
                down = d.parent;
            }
        }
        for dir in self.steps.iter().rev() {
            let Some(rel) = self.dirs.get(dir) else {
                return false;
            };
            joined(&mut self.path, rel.name.as_bytes());
        }
        self.at = Some(to);
        true
    }

    /// Notes that the walk closed `dir`, and lets go of it once it holds no
    /// directory kept, and so of each directory above it that the walk has
    /// closed and that holds no other.
    fn closed(&mut self, dir: DirId) {
        let Some(rel) = self.dirs.get_mut(&dir) else {
            return;
        };
        rel.open = false;
        let mut next = Some(dir);
        while let Some(dir) = next {
            if !self
                .dirs
                .get(&dir)
                .is_some_and(|rel| !rel.open && rel.below == 0)
            {
                return;
            }
            let Some(rel) = self.dirs.remove(&dir) else {
                return;
            };
            next = (rel.depth > 0).then_some(rel.parent);
            if self.at == Some(dir) {
                // `path` goes up with it, to its parent's.
                cut(&mut self.path, rel.name.as_bytes());
                self.at = next;
            }
            if let Some(up) = next.and_then(|up| self.dirs.get_mut(&up)) {
                up.below = up.below.saturating_sub(1);
            }
        }
    }

    /// The directories it keeps.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.dirs.len()
    }

    /// The bytes it holds: its table's slots, the names of the directories
    /// in it (counted even when held in place), and its two buffers.
    #[cfg(test)]
    fn held(&self) -> usize {
        self.dirs.capacity() * (size_of::<(DirId, Rel)>() + 1)
            + self
                .dirs
                .values()
                .map(|rel| rel.name.as_bytes().len())
                .sum::<usize>()
            + self.path.capacity()
            + self.steps.capacity() * size_of::<DirId>()
    }
}

/// Whether `entry`, met by a walk of [`walked_by`], is a file the scan's
/// rules left out, matched by its path below the scan's root, which `rels`
/// builds; the walk is stopped when `stop` is set.
fn left_out_by(
    rels: &mut Option<(&Arc<LeftOut>, Rels<'_>)>,
    entry: &Entry,
    stop: &AtomicBool,
) -> bool {
    rels.as_mut().is_some_and(|(rules, rels)| {
        rels.left_out(entry, |rel| {
            rules.file(rel, &|| stop.load(Ordering::Relaxed))
        })
    })
}

/// `path` with `name` after it, below it when it is not empty.
fn joined(path: &mut Vec<u8>, name: &[u8]) {
    if !path.is_empty() {
        path.push(b'/');
    }
    path.extend_from_slice(name);
}

/// `path` without `name`, the last of it, which [`joined`] put there.
fn cut(path: &mut Vec<u8>, name: &[u8]) {
    let len = path.len().saturating_sub(name.len());
    path.truncate(len.saturating_sub(usize::from(len > 0)));
}

/// Walks the directory `path` and what is under it on its volume. The
/// tally leaves out what lies under each directory the scan did not enter,
/// found by `ways` ([`unentered`]); the bytes on disk count everything. A
/// walk stopped by `stop` has failed, as one that could not read part of
/// the tree has. A walk of `held`, the directory held open for it, reads
/// that directory, whatever `path` leads to by then
/// ([`WalkOptions::held_root`]).
///
/// The tally leaves out as well each file under `path` that `rules` say the
/// saved scan's excludes left out, its bytes counted with those under the
/// unentered directories. A file with a link in both parts counts with what
/// the rows hold, whichever link the walk meets first. The rules hold
/// `path`'s own path below the scan's
/// root, which every file's is matched below: the walk keeps a name and a
/// parent of each directory it has met and not yet closed, and of each
/// above one, and builds a file's path only to match it ([`Rels`]).
#[allow(clippy::too_many_lines)] // one walk, what each event adds to the answer
fn walked_by(
    path: &Path,
    ways: Option<&Ways<'_>>,
    rules: Option<&(Arc<LeftOut>, Vec<u8>)>,
    kept: &Kept,
    stop: &Arc<AtomicBool>,
    held: Option<&Arc<HeldRoot>>,
) -> Walked {
    let opts = walk_options(stop, held);
    let mut seen = HashSet::new();
    let mut allocated = 0u64;
    let mut under_unentered = 0u64;
    // The files with more than one link counted there, met nowhere else yet.
    let mut only_unentered = HashSet::new();
    let mut failed = false;
    let (mut mount, mut linked, mut holds) = (false, false, None);
    let mut tally = Tally::new();
    // What the subdirectories of each directory that leads to an unentered
    // one lead to, and the directories under an unentered one, each kept
    // while it is read: the walk delivers what a directory holds before it
    // closes it.
    let mut leading: HashMap<DirId, Next> = HashMap::new();
    let mut left_out: HashSet<DirId> = HashSet::new();
    // Where there are `rules`, the directories met that are being read or
    // hold one that is, by their names and parents.
    let mut rels = rules.map(|(rules, at)| (rules, Rels::new(at)));
    #[cfg(test)]
    let mut kept_peak = 0;
    let walk = duscope_walk::walk(path, &opts, |event| {
        let entry = match event {
            ScanEvent::Entry(entry) => entry,
            ScanEvent::DirClosed { dir, errno } => {
                failed |= errno.is_some();
                leading.remove(&dir);
                left_out.remove(&dir);
                if let Some((_, rels)) = &mut rels {
                    rels.closed(dir);
                }
                return;
            }
            ScanEvent::Error(_) => {
                failed = true;
                return;
            }
            // A walk that stays on its volume lists a mount without entering
            // it; nothing else here is skipped, but by a rule of a scan, and
            // a later link of a folder it read through another.
            ScanEvent::Skipped { reason, .. } => {
                mount |= !matches!(
                    reason,
                    Skip::Excluded | Skip::ExcludedCache | Skip::Containers | Skip::LaterLink
                );
                return;
            }
            _ => return,
        };
        // Every link of a folder with more than one is met as an entry, the
        // walk's root among them, whether the walk reads it or lists it.
        linked |= entry.kind == Kind::Dir && entry.share == Share::Hardlink;
        // Before what the scan left out is passed over: a deletion takes
        // that too. The home is the reason wherever it is met, in whatever
        // order the walk reads.
        if entry.kind == Kind::Dir && holds != Some("home") {
            holds = kept.holds((entry.dev, entry.ino)).or(holds);
        }
        let counted =
            entry.kind == Kind::Dir || entry.nlink <= 1 || seen.insert((entry.dev, entry.ino));
        if counted {
            allocated = allocated.saturating_add(entry.allocated);
        }
        // Under an unentered directory, or a file the scan's rules left out.
        let under = left_out.contains(&entry.parent);
        if under || left_out_by(&mut rels, &entry, stop) {
            if counted {
                under_unentered = under_unentered.saturating_add(entry.allocated);
                if entry.kind != Kind::Dir && entry.nlink > 1 {
                    only_unentered.insert((entry.dev, entry.ino));
                }
            }
            if let Some(dir) = entry.dir.filter(|_| under) {
                left_out.insert(dir);
            }
            return;
        }
        if entry.kind == Kind::Dir {
            tally.dirs += 1;
        } else {
            tally.files += 1;
            // The scan's rows hold it: it is not among what they leave out.
            if entry.nlink > 1 && only_unentered.remove(&(entry.dev, entry.ino)) {
                under_unentered = under_unentered.saturating_sub(entry.allocated);
            }
        }
        tally.apparent = tally.apparent.saturating_add(entry.apparent);
        tally.allocated = tally.allocated.saturating_add(entry.allocated);
        tally.max_mtime_ns = tally.max_mtime_ns.max(entry.mtime_ns);
        tally.max_ctime_ns = tally.max_ctime_ns.max(entry.ctime_ns);
        tally.add_ctime(entry.ctime_ns);
        if let (Some(dir), Some(ways)) = (entry.dir, ways) {
            // The walk's root is its own parent; a directory whose parent
            // leads to no unentered one leads to none either.
            let way = if dir == entry.parent {
                Some(Some(ways.root))
            } else {
                leading
                    .get(&entry.parent)
                    .and_then(|next| next.get(entry.name.as_bytes()).copied())
            };
            match way {
                Some(None) => {
                    left_out.insert(dir);
                }
                Some(Some(id)) => {
                    let next = (ways.next)(id);
                    if !next.is_empty() {
                        leading.insert(dir, next);
                    }
                }
                None => {}
            }
        }
        #[cfg(test)]
        {
            let rels = rels.as_ref().map_or(0, |(_, rels)| rels.len());
            kept_peak = std::cmp::max(kept_peak, leading.len() + left_out.len() + rels);
        }
    });
    Walked {
        allocated,
        unentered: under_unentered,
        tally,
        failed: failed || walk.is_err(),
        mount,
        linked,
        holds,
        #[cfg(test)]
        kept_peak,
    }
}

/// What no plan moves: the person's home and the index directories, each by
/// the device and inode of every folder that takes it along ([`Way`]),
/// itself among them, so that an item is refused by whatever path it is
/// named, and one that holds such a folder under another name (the source of
/// a bind mount) where the walk that measures it meets it.
#[derive(Default)]
struct Kept {
    /// The home, `HOME`, and each folder on the way to it.
    home: HashSet<(u64, u64)>,
    /// The index directories, each folder on the way to one, and the file of
    /// the saved scan the plan is made from.
    index: HashSet<(u64, u64)>,
    /// The index directories alone, each with its own folders
    /// ([`INDEX_FOLDERS`]): what lies in one is its saved scans, the key of
    /// its handles, its spilled answers and its marks.
    index_dirs: HashSet<(u64, u64)>,
}

/// The folders duscope makes in an index directory.
const INDEX_FOLDERS: [&str; 3] = ["scans", "out", "mcp"];

impl Kept {
    /// What a plan against `index` keeps, its variables read by `env`, each
    /// where it is there: the home; the default index directory
    /// ([`default_dir`]), whichever the command uses; the one
    /// `DUSCOPE_INDEX_DIR` names; and the folder `scans` that holds the saved
    /// scan, with that scan's file. The folder above it is an index directory
    /// where it holds a key ([`KEY_FILE`]), and is otherwise one that someone
    /// put a folder of that name in, whose other files are the person's.
    ///
    /// A relative `HOME` names the folder it leads to from the working
    /// directory, as it does for every program that opens `$HOME`, though
    /// duscope puts nothing of its own there ([`crate::config::base_dir`]).
    ///
    /// # Errors
    ///
    /// As [`takes_along`].
    fn of(index: &Index, env: &dyn Fn(&str) -> Option<OsString>) -> Result<Kept, CoreError> {
        let named = |name: &str| env(name).filter(|dir| !dir.is_empty()).map(PathBuf::from);
        let mut kept = Kept::default();
        if let Some(home) = named("HOME") {
            takes_along(&home, KeptBy::Home, &mut kept.home)?;
        }
        let default = default_dir(env);
        if let Some(dir) = &default {
            kept.index_dir(dir, KeptBy::CacheHome)?;
        }
        if let Some(dir) = named("DUSCOPE_INDEX_DIR").filter(|dir| Some(dir) != default.as_ref()) {
            kept.index_dir(&dir, KeptBy::IndexDir)?;
        }
        let file = index.file();
        let scans = file
            .parent()
            .filter(|dir| dir.file_name() == Some(OsStr::new("scans")));
        if let Some(scans) = scans {
            if let Some((real, _)) = takes_along(scans, KeptBy::Scan, &mut kept.index)?
                && let Some(name) = file.file_name()
                && let Ok(Some(stat)) = crate::live::stat(&real.join(name))
            {
                kept.index.insert(stat.ident());
            }
            if let Some(dir) = scans.parent()
                && let Some((real, _)) = takes_along(dir, KeptBy::Scan, &mut kept.index)?
                && !matches!(crate::live::stat(&real.join(KEY_FILE)), Ok(None))
            {
                kept.index_dir(&real, KeptBy::Scan)?;
            }
        }
        Ok(kept)
    }

    /// Keeps the index directory `dir`, which `by` names, and its own
    /// folders, where it is there.
    fn index_dir(&mut self, dir: &Path, by: KeptBy) -> Result<(), CoreError> {
        let Some((real, ident)) = takes_along(dir, by, &mut self.index)? else {
            return Ok(());
        };
        self.index_dirs.insert(ident);
        for name in INDEX_FOLDERS {
            if let Ok(Some(stat)) = crate::live::stat(&real.join(name))
                && stat.kind == Kind::Dir
            {
                self.index_dirs.insert(stat.ident());
            }
        }
        Ok(())
    }

    /// Why an item is refused that is the entry of device and inode `ident`,
    /// or holds it: the reason, where it takes something kept along.
    fn holds(&self, ident: (u64, u64)) -> Option<&'static str> {
        if self.home.contains(&ident) {
            Some("home")
        } else if self.index.contains(&ident) || self.index_dirs.contains(&ident) {
            Some("index_dir")
        } else {
            None
        }
    }
}

/// What names a folder no plan moves, as an error that could not read the
/// way to it says ([`KeptUnread`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptBy {
    /// `HOME`: the home.
    Home,
    /// `XDG_CACHE_HOME`, or `HOME` without it: the default index directory.
    CacheHome,
    /// `--index-dir`, `DUSCOPE_INDEX_DIR` or the configuration's
    /// `index_dir`.
    IndexDir,
    /// The saved scan the plan is made from, by the path it was opened at.
    Scan,
}

/// The source of a [`CoreError::PathUnreadable`] of a folder that is no
/// item's: one on the way to the home or an index directory, which the plan
/// must find to keep it. So the message says why the plan reads it, and the
/// verb's hint what to set.
#[derive(Debug)]
pub struct KeptUnread {
    /// What names the folder.
    pub by: KeptBy,
    /// Whether the folder's full path, its links followed, is longer than a
    /// read descends ([`crate::live::MAX_PATH_BYTES`]): it may be the right
    /// one, and is refused the same way on every run.
    pub too_long: bool,
    source: std::io::Error,
}

impl KeptUnread {
    /// The one `error` carries, if it is of such a folder.
    #[must_use]
    pub fn of(error: &CoreError) -> Option<&KeptUnread> {
        match error {
            CoreError::PathUnreadable { source, .. } => source.get_ref()?.downcast_ref(),
            _ => None,
        }
    }
}

impl std::fmt::Display for KeptUnread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let way = match self.by {
            KeptBy::Home => "to the home, which HOME names",
            KeptBy::CacheHome => "to the default index directory, under XDG_CACHE_HOME or HOME",
            KeptBy::IndexDir => {
                "to the index directory, which --index-dir, DUSCOPE_INDEX_DIR or the \
                 configuration names"
            }
            KeptBy::Scan => "to the saved scan",
        };
        write!(
            f,
            "{}; it is on the way {way}, and clean moves nothing until it can tell which folder \
             that is",
            self.source
        )
    }
}

impl std::error::Error for KeptUnread {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// A folder: a path of it with no link and no `..`, and its device and inode.
type Folder = (PathBuf, (u64, u64));

/// Adds to `kept` the device and inode of each folder that takes `dir`,
/// which `by` names, along when it moves ([`Way::kept`]), `dir` among them:
/// a relative one from the working directory, and none where that is gone.
/// Gives `dir` where it is there.
///
/// # Errors
///
/// [`CoreError::PathUnreadable`], its source a [`KeptUnread`], where a read
/// on the way failed but for a folder this user may not search: whether an
/// item holds `dir` is then not known.
fn takes_along(
    dir: &Path,
    by: KeptBy,
    kept: &mut HashSet<(u64, u64)>,
) -> Result<Option<Folder>, CoreError> {
    let unread = |path: &Path, source: std::io::Error| {
        // An entry is read through the folder that holds it, whose path the
        // limit is on.
        let too_long = path
            .parent()
            .is_some_and(|dir| dir.as_os_str().len() > crate::live::MAX_PATH_BYTES);
        let kind = source.kind();
        let source = KeptUnread {
            by,
            too_long,
            source,
        };
        CoreError::PathUnreadable {
            path: path.to_owned(),
            source: std::io::Error::new(kind, source),
        }
    };
    let way = if dir.is_absolute() {
        Way::to(dir)
    } else {
        match std::env::current_dir() {
            Ok(cwd) => Way::to(&cwd.join(dir)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(unread(dir, e)),
        }
    };
    if let End::Unread(source) = way.end {
        let next = way.left.last().map(|name| way.at.join(name));
        return Err(unread(&next.unwrap_or(way.at), source));
    }
    kept.extend(way.kept());
    let there = matches!(way.end, End::There);
    Ok(way
        .folders
        .last()
        .filter(|_| there)
        .map(|&ident| (way.at, ident)))
}

/// The way to a folder, walked from `/` one name at a time, each link
/// followed where it is met, as the system looks a path up. Whatever moves a
/// folder passed on it takes the end along, or leaves the path that names
/// the end leading nowhere.
struct Way {
    /// The last folder passed, by a path with no link and no `..` in it.
    at: PathBuf,
    /// The names not passed, the next one last: none where the end is there.
    left: Vec<OsString>,
    /// The device and inode of each folder from `/` to `at`. `..` takes the
    /// last one off: what it left holds nothing of the way.
    folders: Vec<(u64, u64)>,
    /// Those of the folders a link was met in, and of those that hold them.
    before_links: HashSet<(u64, u64)>,
    /// How many links were followed.
    links: usize,
    /// How it ended.
    end: End,
}

/// How a [`Way`] ends.
enum End {
    /// At the folder the path names.
    There,
    /// At a folder this user may not search: the end may lie in it.
    Closed,
    /// Nothing is there, or no folder, or more links than the system
    /// follows.
    Nowhere,
    /// A read failed otherwise.
    Unread(std::io::Error),
}

impl End {
    /// How a way ends whose next name could not be read.
    fn of(source: std::io::Error) -> End {
        match source.kind() {
            std::io::ErrorKind::PermissionDenied => End::Closed,
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => End::Nowhere,
            _ => End::Unread(source),
        }
    }
}

/// The names of `path`, the first one last: `/` where it is absolute, and
/// `..` where it is spelled with it.
fn names(path: &Path) -> impl Iterator<Item = OsString> + '_ {
    let names = path.components().rev();
    names.map(|name| name.as_os_str().to_owned())
}

impl Way {
    /// The way to `path`, absolute.
    fn to(path: &Path) -> Way {
        let mut way = Way {
            at: PathBuf::from("/"),
            left: names(path).collect(),
            folders: Vec::new(),
            before_links: HashSet::new(),
            links: 0,
            end: End::There,
        };
        while let Some(name) = way.left.pop() {
            if let Err(end) = way.step(&name) {
                way.left.push(name);
                way.end = end;
                break;
            }
        }
        way
    }

    /// Goes on by `name`, or says how the way ends before it.
    fn step(&mut self, name: &OsStr) -> Result<(), End> {
        match name.as_bytes() {
            b"/" => self.folders.clear(),
            b"." => return Ok(()),
            b".." => {
                // `/` is its own parent.
                if self.at.pop() {
                    self.folders.pop();
                }
                return Ok(());
            }
            _ => {}
        }
        let next = self.at.join(name);
        match crate::live::stat_in_dir(&next) {
            Ok(Some((stat, _))) if stat.kind == Kind::Dir => {
                self.at = next;
                self.folders.push(stat.ident());
                Ok(())
            }
            Ok(Some((stat, Some(dir)))) if stat.kind == Kind::Symlink => {
                self.before_links.extend(&self.folders);
                if self.links == CheckedDir::LINK_LIMIT {
                    return Err(End::Nowhere);
                }
                self.links += 1;
                let target = dir.read_link(name).map_err(End::of)?;
                self.left.extend(names(&target));
                Ok(())
            }
            Ok(_) => Err(End::Nowhere),
            // A folder passed just now that is no longer one.
            Err(Unread::Changed { .. }) => Err(End::Closed),
            Err(Unread::Io { source, .. }) => Err(End::of(source)),
        }
    }

    /// The device and inode of each folder that takes the end along. None
    /// where the path names nothing and holds no link; but a link that leads
    /// nowhere now (to a disk that is not attached, say) still names the
    /// folder, so those that hold it are kept.
    fn kept(&self) -> HashSet<(u64, u64)> {
        if matches!(self.end, End::Nowhere) && self.links == 0 {
            return HashSet::new();
        }
        let folders = self.folders.iter().chain(&self.before_links);
        folders.copied().collect()
    }
}

/// `dir`, absolute, with every link on the way to it, and it too, followed
/// as far as this user may, and the names after that as they are: so that a
/// read of an entry in `dir` fails as the folder that stops it does, not for
/// a link before it.
#[must_use]
pub fn reached(dir: &Path) -> PathBuf {
    let Way { mut at, left, .. } = crate::live::descent(|| Way::to(dir));
    at.extend(left.iter().rev());
    at
}

/// Why `path` is refused, the first that applies; `None` when it is not.
/// `id` is its entry in `index`, and `under_root` whether the scan's root
/// holds it. For the Trash, a directory that holds a mount point is refused
/// as `mount_point` too, and so is one whose mounts the system cannot tell:
/// a move renames it with every volume mounted in it, which then stays
/// mounted in the Trash and goes when the Trash is emptied. A deletion
/// never crosses a mount, and stops at one ([`clean_execute`]). What is or
/// holds the home or an index directory (`kept`), or lies in an index
/// directory, is refused by either method, whatever the scan's root: with it
/// would go every file the person has, or the saved scans, this plan's own
/// among them.
///
/// # Errors
///
/// [`CoreError::IndexCorrupt`] when the scan's row of it cannot be read:
/// its flags may be what refuses it.
fn refusal(
    path: &Path,
    found: &Found,
    index: &Index,
    (id, under_root): (Option<u32>, bool),
    kept: &Kept,
) -> Result<Option<&'static str>, CoreError> {
    if found.stat.kind == Kind::Symlink {
        return Ok(Some("symlink"));
    }
    // None for an entry that is not a directory, which no row of dirs is.
    let flags: Option<u32> = match id {
        Some(id) => index
            .db()
            .query_row("SELECT flags FROM dirs WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(|e| index.corrupt(&e))?,
        None => None,
    };
    let flags = flags.unwrap_or(0);
    // Before the mount point: a firmlink leads into the Data volume, so its
    // device is not its parent's either.
    if duscope_walk::is_firmlink(path) || flags & FIRMLINK != 0 {
        return Ok(Some("firmlink"));
    }
    // As the system tells a mount point: on Linux a directory on another
    // device than its parent, or the root of a mount, and not a file whose
    // device alone is another, as overlayfs reports a merged directory's.
    if found.mount_point || flags & Flags::MOUNT_ROOT.bits() != 0 {
        return Ok(Some("mount_point"));
    }
    if path.parent().is_none() || id == Some(0) {
        return Ok(Some("root"));
    }
    if found.holds_mount {
        return Ok(Some("mount_point"));
    }
    let ident = found.stat.ident();
    if kept.home.contains(&ident) {
        return Ok(Some("home"));
    }
    let mut in_or_under = std::iter::once(&ident).chain(&found.above);
    if kept.index.contains(&ident) || in_or_under.any(|dir| kept.index_dirs.contains(dir)) {
        return Ok(Some("index_dir"));
    }
    if found.read_only {
        return Ok(Some("read_only_volume"));
    }
    if !under_root {
        return Ok(Some("outside_root"));
    }
    Ok(None)
}

/// What each item the plan moves frees: its bytes, with those of the
/// directories under it the excludes kept the scan out of
/// ([`excluded_bytes`]), less those of each link group or clone group
/// charged under it that has a link or member outside the plan. `explain`
/// counts a sharer outside the item; the plan counts only those outside
/// every item it moves, so two links both in the plan free their bytes
/// once. An upper bound stays one; a group with a sharer outside the plan
/// makes the figure a lower bound. A refused item, one the scan does not
/// hold and one whose contents it did not read keep `explain`'s figures.
///
/// The groups of every item are gathered first, from its range of ids in
/// `shared_members`, and each group's links and members in the whole scan
/// are then read in one pass over each table ([`members_whole`],
/// [`link_sizes`]): the plan reads each table whole once, however many
/// groups it meets. A range read that a damaged key ends early would leave
/// an item's later groups out, and price its bytes as freed though a link
/// lies outside the plan: the pass over `shared_members` counts each
/// item's rows again, and a count that is not the range read's fails
/// `index_corrupt`.
///
/// `links` gives each item's files whose rows say more than one link
/// ([`compared`]), where its rows were read: `shared_members` must name a
/// link group for each and for no other, but where the scan leaves links out
/// of it ([`links_agree`]), and no group has fewer links than a file of
/// it says. An item charged none of its bytes shares them with another
/// entry. Rows that say otherwise fail `index_corrupt`.
/// `stopped` is asked before each statement and at each row and group, and
/// once it says so the plan fails ([`CoreError::PlanStopped`]).
#[allow(clippy::too_many_lines)] // the groups of every item, then each item's figure
fn plan_frees_held(
    index: &Index,
    ids: &[Option<u32>],
    links: Option<&[Links]>,
    planned: &mut [PlanItem],
    stopped: &dyn Fn() -> bool,
) -> Result<(), CoreError> {
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    let go_on = || {
        if stopped() {
            Err(CoreError::PlanStopped)
        } else {
            Ok(())
        }
    };
    let moving: Vec<(usize, u32, u32)> = ids
        .iter()
        .zip(planned.iter())
        .enumerate()
        .filter_map(|(i, (id, item))| {
            let id = (*id).filter(|_| item.action != "refused")?;
            Some((i, id, index.node(id).last_id))
        })
        .collect();
    let mut members = index
        .db()
        .prepare(
            "SELECT link_first, clone_first, id FROM shared_members \
             WHERE id BETWEEN ?1 AND ?2 ORDER BY id",
        )
        .map_err(corrupt)?;
    // The items' ranges never overlap, so a group's links in the plan are
    // the sum of its links in each.
    let (mut links_in, mut clones_in) = (BTreeMap::<u32, u64>::new(), BTreeMap::<u32, u64>::new());
    let mut groups: Vec<BTreeSet<u32>> = Vec::with_capacity(moving.len());
    let mut read = Vec::with_capacity(moving.len());
    // The most links a file of each group says its inode has.
    let mut said_of = BTreeMap::<u32, u32>::new();
    for &(i, first, last) in &moving {
        go_on()?;
        let node = index.node(first);
        let mut said = links.map(|links| links[i].iter());
        let mut under = BTreeSet::new();
        let mut rows_read = 0u64;
        let rows = members
            .query_map([first, last], |row| {
                Ok((
                    row.get::<_, Option<u32>>(0)?,
                    row.get::<_, Option<u32>>(1)?,
                    row.get::<_, u32>(2)?,
                ))
            })
            .map_err(corrupt)?;
        for row in rows {
            go_on()?;
            let (link, clone, member) = row.map_err(corrupt)?;
            rows_read += 1;
            if let Some(g) = link {
                match said.as_mut().map(Iterator::next) {
                    Some(Some(&(file, nlink))) if file == member => {
                        let most = said_of.entry(g).or_default();
                        *most = u32::max(*most, nlink);
                    }
                    Some(other) => {
                        let file = other.map_or(member, |&(file, _)| file.min(member));
                        links_agree(index, file)?;
                        said = None;
                    }
                    None => {}
                }
                *links_in.entry(g).or_default() += 1;
                under.insert(g);
            }
            if let Some(g) = clone {
                *clones_in.entry(g).or_default() += 1;
                under.insert(g);
            }
        }
        if let Some(&(file, _)) = said.as_mut().and_then(Iterator::next) {
            links_agree(index, file)?;
        }
        if !node.is_dir() && !node.charged && under.is_empty() {
            return Err(corrupt(misplaced(
                "files",
                first,
                "its bytes are charged to another entry, and it shares them with none",
            )));
        }
        groups.push(under);
        read.push(rows_read);
    }
    // A link group has as many links as its inode, and a clone group as
    // many members as it has rows.
    let ranges: Vec<(u32, u32)> = moving
        .iter()
        .map(|&(_, first, last)| (first, last))
        .collect();
    let (whole, clones) = members_whole(index, &ranges, &clones_in, &go_on)?;
    for ((&(first, last), &n), &m) in ranges.iter().zip(&read).zip(&whole) {
        if n != m {
            return Err(corrupt(layout_error(format!(
                "shared_members: a read of the ids {first} to {last} gave {n} rows, a read of \
                 the whole table {m}"
            ))));
        }
    }
    let mut links = link_sizes(index, &links_in, &go_on)?;
    for (group, size) in &mut links {
        *size = u64::max(*size, said_of.get(group).copied().unwrap_or(0).into());
    }
    let mut outside = BTreeSet::new();
    for (within, sizes) in [(&links_in, &links), (&clones_in, &clones)] {
        for (&g, &n) in within {
            go_on()?;
            if sizes.get(&g).copied().unwrap_or(0) > n {
                outside.insert(g);
            }
        }
    }
    for (&(i, first, last), under) in moving.iter().zip(&groups) {
        go_on()?;
        let item = &mut planned[i];
        if item.frees_bytes.is_none() {
            continue;
        }
        let node = index.node(first);
        let excluded = excluded_bytes(index, first, last).map_err(corrupt)?;
        let total = if node.is_dir() || node.charged {
            node.allocated.saturating_add(excluded)
        } else {
            0
        };
        let (mut kept, mut shared) = (0u64, false);
        for &g in under {
            go_on()?;
            if outside.contains(&g) {
                shared = true;
                if (first..=last).contains(&g) {
                    kept += index.node(g).allocated;
                }
            }
        }
        item.frees_bytes = Some(total.saturating_sub(kept));
        item.frees_kind = Some(if item.frees_kind == Some("upper_bound") {
            "upper_bound"
        } else if shared {
            "lower_bound"
        } else {
            "exact"
        });
    }
    Ok(())
}

/// [`plan_frees_held`], the items' rows not read before it.
#[cfg(test)]
fn plan_frees(
    index: &Index,
    ids: &[Option<u32>],
    planned: &mut [PlanItem],
    stopped: &dyn Fn() -> bool,
) -> Result<(), CoreError> {
    plan_frees_held(index, ids, None, planned, stopped)
}

/// Fails where `file`'s row and `shared_members` disagree on whether it has
/// another link, but in a scan that leaves links out of that table: an
/// import, whose file may not say how many links a file has, and one that met
/// an overlay volume, whose inode numbers the scan's accounting does not
/// trust ([`crate::accounting::charge`]).
fn links_agree(index: &Index, file: u32) -> Result<(), CoreError> {
    let overlay = |v: &IndexVolume| v.fs_type.eq_ignore_ascii_case("overlay");
    if index.imported() || index.volumes().iter().any(overlay) {
        return Ok(());
    }
    Err(index.corrupt(&misplaced(
        "files",
        file,
        "its nlink and shared_members do not agree on whether it has another link",
    )))
}

/// The rows of `shared_members` in each range of `ranges` (which never
/// overlap), counted, and the size of each clone group of `clones_in`, by
/// its first id: the rows that name it. One read of the whole table, which
/// no damaged key ends, each id held above the one before and below the
/// scan's count ([`Ascending`]): a page read twice in place of another
/// fails. The table has no index by group (the format promises no
/// secondary index), so a statement for each group would read it whole
/// again for each. `go_on` is asked before the statement and at each row.
fn members_whole(
    index: &Index,
    ranges: &[(u32, u32)],
    clones_in: &BTreeMap<u32, u64>,
    go_on: &dyn Fn() -> Result<(), CoreError>,
) -> Result<(Vec<u64>, BTreeMap<u32, u64>), CoreError> {
    let mut counts = vec![0u64; ranges.len()];
    let mut sizes = BTreeMap::new();
    if ranges.is_empty() {
        return Ok((counts, sizes));
    }
    go_on()?;
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    // The ranges in id order, with where each lies in `ranges`.
    let mut sorted: Vec<(u32, u32, usize)> = (0..)
        .zip(ranges)
        .map(|(k, &(first, last))| (first, last, k))
        .collect();
    sorted.sort_unstable();
    let mut stmt = index
        .db()
        .prepare("SELECT id, clone_first FROM shared_members")
        .map_err(corrupt)?;
    let mut rows = stmt.query([]).map_err(corrupt)?;
    let mut ids = Ascending::new("shared_members");
    let mut at = 0;
    while let Some(row) = rows.next().map_err(corrupt)? {
        go_on()?;
        let id: u32 = row.get(0).map_err(corrupt)?;
        ids.hold(id).map_err(corrupt)?;
        if id >= index.len() {
            return Err(corrupt(misplaced(
                "shared_members",
                id,
                &format!("its id is not below n_entries {}", index.len()),
            )));
        }
        while sorted.get(at).is_some_and(|&(_, last, _)| last < id) {
            at += 1;
        }
        if let Some(&(first, _, k)) = sorted.get(at)
            && first <= id
        {
            counts[k] += 1;
        }
        if let Some(group) = row.get::<_, Option<u32>>(1).map_err(corrupt)?
            && clones_in.contains_key(&group)
        {
            let size = sizes.entry(group).or_insert(0u64);
            *size = size.saturating_add(1);
        }
    }
    Ok((counts, sizes))
}

/// The links of each group of `links_in`, by its first id: its inode's
/// count, from one read of the whole of `hardlinks`, which no damaged key
/// ends, each key held above the one before ([`Ascending`]). Every group
/// `shared_members` names has its row: one the read did not give fails, and
/// so does a count no inode has, below 1 or past 32 bits.
/// `go_on` is asked before the statement and at each row.
fn link_sizes(
    index: &Index,
    links_in: &BTreeMap<u32, u64>,
    go_on: &dyn Fn() -> Result<(), CoreError>,
) -> Result<BTreeMap<u32, u64>, CoreError> {
    let mut sizes = BTreeMap::new();
    if links_in.is_empty() {
        return Ok(sizes);
    }
    go_on()?;
    let corrupt = |e: rusqlite::Error| index.corrupt(&e);
    let mut stmt = index
        .db()
        .prepare("SELECT dev, ino, first_id, nlink FROM hardlinks")
        .map_err(corrupt)?;
    let mut rows = stmt.query([]).map_err(corrupt)?;
    let mut keys = Ascending::new("hardlinks");
    while let Some(row) = rows.next().map_err(corrupt)? {
        go_on()?;
        let key: (i64, i64) = (row.get(0).map_err(corrupt)?, row.get(1).map_err(corrupt)?);
        keys.hold(key).map_err(corrupt)?;
        let group: u32 = row.get(2).map_err(corrupt)?;
        if !links_in.contains_key(&group) {
            continue;
        }
        let nlink: i64 = row.get(3).map_err(corrupt)?;
        let links = u32::try_from(nlink)
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| {
                corrupt(layout_error(format!(
                    "hardlinks: the nlink {nlink} of the group {group} is no link count"
                )))
            })?;
        let size = sizes.entry(group).or_insert(0);
        *size = u64::max(*size, links.into());
    }
    if let Some(group) = links_in.keys().find(|group| !sizes.contains_key(group)) {
        return Err(corrupt(layout_error(format!(
            "shared_members names the link group {group}, which no row of hardlinks holds"
        ))));
    }
    Ok(sizes)
}

/// The plan's row for `path`: its facts, and its action.
fn plan_item(
    path: &Path,
    stat: &EntryStat,
    facts: &Explain,
    reason: Option<&'static str>,
    method: Method,
) -> PlanItem {
    let path_bytes = path.as_os_str().as_bytes().to_vec();
    let name = path.file_name().unwrap_or(OsStr::new("/")).as_bytes();
    let (name, name_raw) = name_fields(name);
    let (path_text, path_raw) = path_fields(&path_bytes);
    PlanItem {
        path: path_text,
        path_bytes,
        name,
        name_raw,
        kind: kind_of(stat),
        allocated_bytes: facts.allocated_bytes,
        frees_bytes: facts.freeable_now_bytes,
        frees_kind: facts.freeable_kind,
        nlink: facts.nlink,
        links_outside_subtree: facts.links_outside_subtree,
        regenerable_by: facts.regenerable_by,
        action: if reason.is_some() {
            "refused"
        } else {
            method.as_str()
        },
        reason,
        outcome: None,
        error: None,
        path_raw,
    }
}

/// Acts on each item the plan does not refuse, by its method, recording its
/// outcome: `trashed` or `deleted`, or `failed` with why. An item that
/// failed as the plan was made again ([`clean_recheck_until`]) counts as
/// failed here and is left, one refused then with no outcome, as any
/// refused item has none.
///
/// - **The Trash.** An item whose path no longer holds what the plan saw
///   (gone, or another device and inode) is `path_changed` and left alone;
///   a directory the mount table, read again, lists a mount point in, or
///   cannot be read for, is `refused_path` and left alone; one whose volume
///   has no Trash is `trash_unavailable` and left where it is: nothing is
///   ever removed in its place.
/// - **`--permanent`.** The item is deleted through descriptors, by
///   `duscope-walk`'s [`unlink_checked`](duscope_walk::unlink_checked) and
///   [`remove_dir_checked`](duscope_walk::remove_dir_checked); a change on
///   the way to it or under it is `path_changed`, a mount point under it,
///   a btrfs subvolume (whose hint names `btrfs subvolume delete`, not
///   `umount`), a directory whose mount the system cannot tell, or a folder
///   with more than one hard link, `refused_path`, and what was deleted
///   before a failure stays deleted and counts in `freed_bytes`.
pub fn clean_execute(plan: &mut Plan) -> CleanOutcome {
    clean_execute_until(plan, &AtomicBool::new(false))
}

/// [`clean_execute`], stopped between two items once `stop` is set (Ctrl-C
/// from a shell): the items it did not reach keep no `outcome`
/// ([`Plan::unreached_count`]), and one that failed as the plan was made
/// again counts as failed wherever it is. The item under way when it is set
/// goes on to its end: a move to the Trash is one rename, and a directory
/// `--permanent` is deleting is deleted whole.
pub fn clean_execute_until(plan: &mut Plan, stop: &AtomicBool) -> CleanOutcome {
    let mut outcome = CleanOutcome::default();
    let method = plan.method;
    for (item, &ident) in plan.plan.items.iter_mut().zip(&plan.idents) {
        // Found gone, replaced or refused as the plan was made again after
        // the answer ([`clean_recheck_until`]): left where it is, and a
        // failure, since the answer was to act on it. A refused item has no
        // outcome.
        if item.error.is_some() {
            if item.action != "refused" {
                item.outcome = Some("failed");
            }
            outcome.failed_count += 1;
            continue;
        }
        if item.action == "refused" {
            continue;
        }
        if stop.load(Ordering::Relaxed) {
            continue;
        }
        let done = match method {
            Method::Trash => trash(item, ident),
            Method::Permanent => delete(item, ident, &mut outcome.freed_bytes),
        };
        match done {
            Ok(()) if method == Method::Trash => {
                item.outcome = Some("trashed");
                outcome.trashed_count += 1;
                outcome.trashed_bytes += item.allocated_bytes;
            }
            Ok(()) => {
                item.outcome = Some("deleted");
                outcome.deleted_count += 1;
            }
            Err(error) => {
                item.outcome = Some("failed");
                item.error = Some(error);
                outcome.failed_count += 1;
            }
        }
        slowed(stop);
    }
    outcome
}

/// `DUSCOPE_TEST_SLOW_CLEAN_MS`, in a debug build: how long the act waits
/// after each item it acted on, or until `stop` is set, so that a test can
/// stop it between two.
fn slowed(stop: &AtomicBool) {
    let wait = cfg!(debug_assertions)
        .then(|| std::env::var("DUSCOPE_TEST_SLOW_CLEAN_MS").ok())
        .flatten()
        .and_then(|ms| ms.parse().ok())
        .map(std::time::Duration::from_millis);
    if let Some(wait) = wait {
        let started = std::time::Instant::now();
        while started.elapsed() < wait && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// Moves `item` to the Trash when, for a directory, the mount table, read
/// again, lists no mount point in it (one mounted since the plan would go
/// with it), and its path still holds `ident`: `duscope-walk` checks that
/// as it moves the item, through the descriptor of its directory, which it
/// opens from `/` without following a link.
fn trash(item: &PlanItem, ident: (u64, u64)) -> Result<(), ErrorObject> {
    let path = Path::new(OsStr::from_bytes(&item.path_bytes));
    if item.kind == "dir" {
        no_mount_in(path, ident)?;
    }
    duscope_walk::move_to_trash(path, ident).map_err(|e| trash_error(&item.path, e))
}

/// The hint for an item on a volume where Finder moves items to the Trash
/// and duscope does not, which holds where the volume has no Trash either:
/// the way that keeps it, before the one that does not.
const BY_HAND: &str = "Move it to the Trash in Finder, if its volume has one; duscope clean --permanent deletes it \
     for good";

/// The hint of an item whose volume has no Trash the tool can use, under an
/// MCP tool call: the tool moves to the Trash and nothing else, so it names
/// no flag, and the entry is the person's to remove.
const NO_TRASH_FOR_A_TOOL: &str = "Tell the person its volume has no Trash this tool can use; they \
     can remove it themselves if they want it gone";

/// [`BY_HAND`] under an MCP tool call, which names no flag.
const BY_HAND_FOR_A_TOOL: &str = "Tell the person its volume has no Trash this tool can use; they \
     can move it to the Trash in Finder, if its volume has one, or remove it themselves";

/// The error object of a move of the item at `path` to the Trash that
/// failed with `error`. Under an MCP tool call ([`crate::live::is_checked`])
/// a volume without a Trash the move can use is left to the person: the
/// command line's hint names `--permanent`, which the tool does not offer.
fn trash_error(path: &str, error: TrashError) -> ErrorObject {
    let tool = crate::live::is_checked();
    match error {
        TrashError::Changed { .. } => changed(path),
        TrashError::Unavailable(message) => error_object(
            "trash_unavailable",
            message,
            Some(if tool {
                NO_TRASH_FOR_A_TOOL
            } else {
                "Rerun duscope clean with --permanent to delete it: its volume has no Trash"
            }),
        ),
        TrashError::ByPathOnly(message) => error_object(
            "trash_unavailable",
            message,
            Some(if tool { BY_HAND_FOR_A_TOOL } else { BY_HAND }),
        ),
        TrashError::Failed(message) => failed_object(message, None),
    }
}

/// `refused_path` when the mount table lists a mount point at the
/// directory `dir`, the plan's `ident`, or under it, or cannot be read: a
/// move to the Trash would take the volume along, mounted in the Trash. The
/// directory is looked for where it is, through the descriptor of the one
/// holding it ([`CheckedDir::mount_point_under`]): one that is no longer
/// there, or is reached through a link, is `path_changed`.
///
/// The mount point is named by the path the system gives for it now, which
/// lies wherever the directory has been moved to since. Under an MCP tool
/// call ([`crate::live::is_checked`]) that may be outside the client's
/// roots, so the answer names the item alone.
fn no_mount_in(dir: &Path, ident: (u64, u64)) -> Result<(), ErrorObject> {
    let gone = || changed(&dir.to_string_lossy());
    // The plan refuses `/`, the one path without both.
    let (Some(parent), Some(name)) = (dir.parent(), dir.file_name()) else {
        return Err(gone());
    };
    let point = match CheckedDir::open(parent) {
        Ok(holding) if holding.stat(name).is_ok_and(|stat| stat.ident() == ident) => {
            holding.mount_point_under(name)
        }
        Ok(_) | Err(RemoveError::Changed { .. }) => return Err(gone()),
        Err(e) => Err(std::io::Error::other(e)),
    };
    match point {
        Ok(None) => Ok(()),
        Ok(Some(_)) if crate::live::is_checked() => Err(refused_object(
            format!(
                "a volume is mounted at {} or in it, and a move to the Trash would take it \
                 along, so it was not moved",
                dir.display()
            ),
            Some(&format!(
                "Run umount on the volume mounted in {} first, then duscope clean again",
                dir.display()
            )),
        )),
        Ok(Some(point)) => Err(refused_object(
            format!(
                "{} is a mount point in {}, and a move to the Trash would take its volume along, \
                 so it was not moved",
                point.display(),
                dir.display()
            ),
            Some(&format!(
                "Run umount {} first, then duscope clean again",
                point.display()
            )),
        )),
        Err(e) => Err(refused_object(
            format!(
                "cannot tell whether a volume is mounted in {} ({e}), and a move to the Trash \
                 would take one along, so it was not moved",
                dir.display()
            ),
            Some(UNKNOWN_MOUNTS),
        )),
    }
}

/// The hint for a directory whose mounts the system cannot tell, which
/// neither the Trash nor a deletion acts on.
const UNKNOWN_MOUNTS: &str = "Run duscope clean again where the system's mount table can be read";

/// Deletes `item`, adding to `freed` the bytes on disk its deletion frees:
/// its parent directory opened from `/` one component at a time without
/// following a symbolic link, then the item itself, through that
/// directory's descriptor, only when its device and inode are still
/// `ident`, the plan's; a directory with everything under it, bottom up,
/// never through a link or across a mount.
fn delete(item: &PlanItem, ident: (u64, u64), freed: &mut u64) -> Result<(), ErrorObject> {
    let path = Path::new(OsStr::from_bytes(&item.path_bytes));
    // The plan refuses `/`, the one path without both.
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(changed(&item.path));
    };
    CheckedDir::open(parent)
        .and_then(|dir| {
            if item.kind == "dir" {
                duscope_walk::remove_dir_checked(&dir, name, ident, freed)
            } else {
                duscope_walk::unlink_checked(&dir, name, ident, freed)
            }
        })
        .map_err(|e| removal_error(path, &e))
}

/// The error object of a deletion of `item` that failed with `error`.
fn removal_error(item: &Path, error: &RemoveError) -> ErrorObject {
    match error {
        RemoveError::Changed { path } if path == item => changed(&item.to_string_lossy()),
        RemoveError::Changed { path } => {
            let message = if item.starts_with(path) {
                format!(
                    "{}, on the way to {}, is no longer the directory the plan saw, so nothing \
                     was deleted",
                    path.display(),
                    item.display()
                )
            } else {
                format!(
                    "{} changed while {} was being deleted, so the deletion stopped there",
                    path.display(),
                    item.display()
                )
            };
            error_object(
                "path_changed",
                message,
                Some("Run duscope clean again to plan what is there now"),
            )
        }
        RemoveError::Mount { path } => refused_object(
            format!(
                "{} is a mount point or another volume, which clean never crosses: it and the \
                 directories above it in {} were left",
                path.display(),
                item.display()
            ),
            Some(&format!(
                "Run umount {} first, then duscope clean again",
                path.display()
            )),
        ),
        // Not mounted on its own: no umount applies.
        RemoveError::Subvolume { path } => refused_object(
            format!(
                "{} is a btrfs subvolume, which clean never crosses: it and the directories \
                 above it in {} were left",
                path.display(),
                item.display()
            ),
            Some(&format!(
                "Run btrfs subvolume delete {} first, then duscope clean again",
                path.display()
            )),
        ),
        RemoveError::MountUnknown { path, .. } => refused_object(
            if path == item {
                format!("{error}, so nothing in it was deleted")
            } else {
                format!(
                    "{error}, so it and the directories above it in {} were left",
                    item.display()
                )
            },
            Some(UNKNOWN_MOUNTS),
        ),
        // Found by the next plan (`hard_linked_folder`): no flag empties it.
        RemoveError::Linked { path } => refused_object(
            format!(
                "{} has more than one hard link, and deleting what it holds would empty it \
                 under each of them: it and the directories above it in {} were left",
                path.display(),
                item.display()
            ),
            Some("Run duscope clean again to plan what is there now"),
        ),
        RemoveError::Io { path, source } => {
            failed_object(format!("cannot delete {}: {source}", path.display()), None)
        }
    }
}

/// `path_changed` for the item at `path`.
fn changed(path: &str) -> ErrorObject {
    error_object(
        "path_changed",
        format!("{path} is not what the plan saw: it has gone or been replaced"),
        Some("Run duscope clean again to plan what is there now"),
    )
}

/// An error object for an item, its advice fields the code's defaults
/// ([`crate::envelope::ERROR_TABLE`]).
fn error_object(code: &'static str, message: impl Into<String>, hint: Option<&str>) -> ErrorObject {
    ErrorObject::new(code, message.into(), hint.map(str::to_owned))
}

/// [`error_object`] for an item `refused_path` refuses: the person's to
/// settle, unlike a path a command names outside what it may read (the
/// code's default, `agent`), since what is refused is theirs, a volume
/// mounted in it or a figure they approved.
fn refused_object(message: impl Into<String>, hint: Option<&str>) -> ErrorObject {
    ErrorObject {
        fixable_by: "user",
        ..error_object("refused_path", message, hint)
    }
}

/// [`error_object`] for an item the system would not move or delete
/// (`io_error`): the same answer again, as nothing that would change it is
/// known.
fn failed_object(message: impl Into<String>, hint: Option<&str>) -> ErrorObject {
    ErrorObject {
        retryable: false,
        ..error_object("io_error", message, hint)
    }
}

#[cfg(test)]
use tests::walked;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod recheck_tests;
