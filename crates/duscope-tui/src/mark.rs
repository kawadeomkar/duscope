//! `d`, `D` and `yes`: the viewer's way to the Trash.
//!
//! `d` marks the selection and `d` on a marked entry unmarks it; a folder's
//! mark covers what is under it, so marking a folder drops the marks inside
//! it and an entry inside a marked folder is not marked again. `D` opens the
//! mark pane: the plan [`clean_plan`] makes of the marked paths, each
//! planned at its own path while its folder still resolves to itself (a
//! folder that leads elsewhere now fails the plan, so it never holds an
//! entry but the one marked), printed as `clean` prints it: the same
//! table, the same line under it and the same question, asked once. Only
//! `yes` typed in full (and `⏎`) moves anything, through
//! [`clean_execute`](duscope_core::clean::clean_execute), to the Trash and
//! nowhere else; any other answer closes the pane and moves nothing. `yes`
//! is to the plan shown, which may have waited for it a long time: the plan
//! is made again beside the viewer first ([`clean_recheck_until`]), and
//! what the marks free now held to what the pane showed, within 1%. Past it
//! nothing moves and the pane says what changed; a mark gone or replaced
//! since is not moved, and the others go. A plan with a refused item moves
//! nothing, as `clean` without `--skip-refused` does, and a plan that
//! cannot be made says why.
//! A plan that measured items from the tree, since they changed after the
//! saved scan, says so under its line, as `clean` warns of it
//! (`changed_since_scan`): the map shows the scan's sizes, the pane what is
//! there now. So does one with an item it could not read whole.
//!
//! A plan walks every marked folder, which takes as long as a scan of it,
//! so it is made beside the viewer ([`PlanJob`]). The pane opens measuring,
//! the viewer answering its keys meanwhile: `Esc` gives the plan up,
//! `Ctrl-C` quits, and nothing typed counts until the plan has been shown.
//! The result comes back as [`Input::Planned`](crate::Input::Planned), and
//! only the pane that asked for it takes it, by its serial number, so a
//! plan given up on can never stand for marks made since.
//!
//! A mark keeps the absolute path its entry had when `d` marked it, and
//! the plan is of those paths: none is built again from the saved scan's
//! rows when `D` is pressed. Once a read of the saved scan the viewer reads
//! has failed, every entry of it reads as empty and the path of any entry
//! as the viewer's root ([`failed_read`]): `d` marks nothing then and `D`
//! plans nothing, each saying why, as the key line does from then on. A
//! read that returns its error, the plan's own and the rescan's included,
//! counts the same ([`keep_failed_read`]).
//!
//! The marks cross a reload by those paths: each lands on the entry at the
//! same path in the new scan, or is dropped.
//!
//! What moved stays on the map for the session as a freed tile (the saved
//! scan is not changed; a rescan measures the tree again) and is counted for
//! the summary the binary prints when the viewer closes. Neither it nor a
//! folder that holds it can be marked again before a rescan: the saved
//! scan still counts its bytes, which a second move would count twice.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use duscope_core::CoreError;
use duscope_core::clean::{
    CleanItem, CleanOutcome, Drift, Method, Plan, clean_plan_until, clean_recheck_until, plan_acts,
};
use duscope_core::envelope::{CleanPlan, PlanItem};
use duscope_core::index::Index;
use duscope_core::query::{ExplainQuery, SizeKind, TreeView, abs_path};
use duscope_core::resolve::resolve_path;
use duscope_core::rules::Caches;
use duscope_treemap::cells::{Cell, Color};
use duscope_treemap::packs::Roles;
use duscope_treemap::paint::{DrawnKind, Glyphs};
use ratatui_core::layout::Rect;

use crate::cursor::outline;
use crate::layout::inner;
use crate::mask::{self, BOTTOM, TOP};
use crate::panes::Sources;
use crate::widgets::{Canvas, Span, thousands};
use crate::zoom::Map;

/// What `d` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Toggled {
    /// The entry is marked now.
    Marked,
    /// The entry was marked and is not now.
    Unmarked,
    /// Nothing changed: the viewer's root cannot be marked.
    Root,
    /// Nothing changed: this marked folder covers the entry.
    Inside(u32),
    /// Nothing changed: a read of the saved scan has failed, and the
    /// entry's path would be the root's; why ([`failed_read`]).
    Unread(String),
}

/// The marked entries, each a subtree no other mark is inside, with the
/// absolute path each had when it was marked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    marks: BTreeMap<u32, Vec<u8>>,
}

impl Marks {
    /// Whether nothing is marked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.marks.is_empty()
    }

    /// How many marks there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.marks.len()
    }

    /// Whether `id` itself carries a mark.
    #[must_use]
    pub fn holds(&self, id: u32) -> bool {
        self.marks.contains_key(&id)
    }

    /// The marked ids, in pre-order: the plan's order.
    #[must_use]
    pub fn ids(&self) -> Vec<u32> {
        self.marks.keys().copied().collect()
    }

    /// Takes the mark off `id`, when it has one.
    pub fn remove(&mut self, id: u32) {
        self.marks.remove(&id);
    }

    /// The marks' absolute paths, each as it was when its entry was marked,
    /// in the order of [`Marks::ids`]: what `D` plans, and what a reload
    /// carries (a new scan may be rooted elsewhere than the view, and a
    /// path relative to a root would name another entry there).
    #[must_use]
    pub fn paths(&self) -> Vec<Vec<u8>> {
        self.marks.values().cloned().collect()
    }

    /// Marks the entry of `view` at each of `paths` (absolute, as
    /// [`Marks::paths`] gives them, already free of nesting): the entry at
    /// that same path, or none when `view` no longer holds one there. How
    /// many were dropped.
    pub fn restore(&mut self, view: &dyn TreeView, paths: &[Vec<u8>]) -> usize {
        let mut dropped = 0;
        for path in paths {
            match entry_at(view, path) {
                Some(id) => {
                    self.marks.insert(id, path.clone());
                }
                None => dropped += 1,
            }
        }
        dropped
    }

    /// `d` on `id`: the entry is marked, with its absolute path, or
    /// unmarked if it was; a folder's mark replaces the marks inside it.
    /// The root and an entry inside a marked folder are left as they are,
    /// and so is every mark when a read of the saved scan `view` reads has
    /// failed, before or during this one's reads: the entry's path would be
    /// the root's, or a path cut short. Taking a mark off reads nothing.
    pub fn toggle(&mut self, view: &dyn TreeView, id: u32) -> Toggled {
        if id == 0 {
            return Toggled::Root;
        }
        if self.marks.remove(&id).is_some() {
            return Toggled::Unmarked;
        }
        let node = view.node(id);
        let mut at = node.parent;
        let mut inside = None;
        while at != 0 {
            if self.marks.contains_key(&at) {
                inside = Some(at);
                break;
            }
            at = view.node(at).parent;
        }
        let path = abs_path(view, id);
        if let Some(why) = view.as_index().and_then(|(index, _)| unreadable(index)) {
            return Toggled::Unread(why);
        }
        if let Some(folder) = inside {
            return Toggled::Inside(folder);
        }
        if node.last_id > id {
            let below: Vec<u32> = self
                .marks
                .range(id + 1..=node.last_id)
                .map(|(&marked, _)| marked)
                .collect();
            for marked in below {
                self.marks.remove(&marked);
            }
        }
        self.marks.insert(id, path);
        Toggled::Marked
    }

    /// The bytes the marks cover, in `size`.
    #[must_use]
    pub fn total(&self, view: &dyn TreeView, size: SizeKind) -> u64 {
        self.marks.keys().map(|&id| view.node(id).size(size)).sum()
    }

    /// Outlines the marked tiles of `map`, drawn in `area`, in the pack's
    /// red, a `✕` on the top edge where the tile is wide enough.
    pub fn paint(&self, canvas: &mut Canvas<'_>, area: Rect, map: &Map) {
        let roles = canvas.pack.roles;
        let glyph = if canvas.glyphs == Glyphs::Ascii {
            " x "
        } else {
            " ✕ "
        };
        for &id in self.marks.keys() {
            let Some(index) = map.own(id) else {
                continue;
            };
            if let Some((x, y, w, _)) = outline(canvas, area, map.tiles()[index].rect, roles.red)
                && w >= 5
            {
                canvas.spans(x + 1, y, x + w - 1, &[Span::bold(glyph, roles.red)]);
            }
        }
    }
}

/// What the viewer says once a read of a saved scan it reads has failed,
/// of its rows (`view`'s) or of its facts and plans (`sources`', which for
/// a scan run for the viewer are of the copy it saved): the read's own
/// error, the first. From then on every entry of that scan reads as empty,
/// and the path of any entry of the view as its root, or one cut short:
/// `d`, `D`, `y` and `o` act on none, `i` gives no figure, and the key line
/// says this. A read that returned its error rather than leave the entries
/// empty counts the same once kept ([`keep_failed_read`]). One rule for
/// both scans: a scan held in memory keeps its paths, but its saved copy is
/// what `D` plans against. `None` while every read has worked.
#[must_use]
pub fn failed_read(view: &dyn TreeView, sources: &Sources<'_>) -> Option<String> {
    // Kept only while none of the indexes had failed: the first, if kept.
    let returned = sources.failed.borrow().as_ref().map(|e| match e {
        CoreError::IndexCorrupt { message, .. } => message.clone(),
        e => e.to_string(),
    });
    let viewed = view.as_index().map(|(index, _)| index);
    let read = sources.index.map(|(index, _)| index);
    returned
        .or_else(|| viewed.into_iter().chain(read).find_map(Index::failure))
        .as_deref()
        .map(said)
}

/// Keeps `e`, the error a read of the saved scan in `sources` returned
/// where a read the index keeps as failed would leave its entries empty
/// (one of `explain`'s own statements for `i`, the plan's own open and
/// reads of the file for `D`, the rescan's for `r`), as the viewer's failed
/// read, when it is the first: from then on it stands as one the index
/// keeps does ([`failed_read`]), and the binary ends the session with it.
/// Any other error than a failed read of a saved scan
/// ([`CoreError::IndexCorrupt`]) is not kept. True when it was kept.
pub fn keep_failed_read(view: &dyn TreeView, sources: &Sources<'_>, e: CoreError) -> bool {
    if !matches!(e, CoreError::IndexCorrupt { .. }) || failed_read(view, sources).is_some() {
        return false;
    }
    *sources.failed.borrow_mut() = Some(e);
    true
}

/// The failed read of `index`, as the viewer says it; `None` if none failed.
fn unreadable(index: &Index) -> Option<String> {
    index.failure().as_deref().map(said)
}

/// A failed read's error, as the viewer says it.
fn said(failure: &str) -> String {
    format!("cannot read the saved scan: {failure}")
}

/// The entry of `view` at the absolute path `path`: `None` where `view`'s
/// root does not hold it, where it is the root itself (which is never
/// marked), or where there is no such entry.
fn entry_at(view: &dyn TreeView, path: &[u8]) -> Option<u32> {
    let root = view.root_path().as_os_str().as_bytes();
    let rest = path.strip_prefix(root)?;
    let rel = if root.ends_with(b"/") {
        rest
    } else {
        rest.strip_prefix(b"/")?
    };
    if rel.is_empty() {
        return None;
    }
    crate::cursor::lookup(view, rel)
}

/// What the viewer moved to the Trash this session: each freed subtree's
/// first id and last, which the map paints as freed tiles until a rescan.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Freed {
    ranges: BTreeMap<u32, u32>,
}

impl Freed {
    /// Whether nothing has been freed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Records `id` and what is under it, moved to the Trash.
    pub fn add(&mut self, view: &dyn TreeView, id: u32) {
        self.ranges.insert(id, view.node(id).last_id);
    }

    /// Whether `id` was freed, itself or with a folder above it.
    #[must_use]
    pub fn covers(&self, id: u32) -> bool {
        self.ranges
            .range(..=id)
            .next_back()
            .is_some_and(|(_, &last)| id <= last)
    }

    /// Whether something below `id`, whose subtree ends at `last`, was
    /// freed: the folder holds what moved.
    #[must_use]
    pub fn below(&self, id: u32, last: u32) -> bool {
        id < last && self.ranges.range(id + 1..=last).next().is_some()
    }

    /// Paints what was freed: every tile drawn for a freed entry takes the
    /// pack's surface colour (hatched where the cells have no colour to
    /// read), half a cell at a time at a tile's top and bottom edges, and a
    /// freed entry's own tile says so where it is wide enough.
    pub fn paint(&self, canvas: &mut Canvas<'_>, area: Rect, map: &Map) {
        if self.ranges.is_empty() {
            return;
        }
        let roles = canvas.pack.roles;
        let ascii = canvas.glyphs == Glyphs::Ascii;
        let halves = !ascii && !canvas.pack.shades;
        let hatch = match (canvas.pack.shades, ascii) {
            (false, _) => ' ',
            (true, false) => '╱',
            (true, true) => '/',
        };
        let (w, h) = (map.cells.width(), map.cells.height());
        let mut flags = vec![0u8; usize::from(w) * usize::from(h)];
        for tile in map.tiles().iter().filter(|tile| self.covers(tile.id)) {
            mask::mark(&mut flags, tile.rect, w, h);
        }
        for y in 0..h.min(area.height) {
            for x in 0..w.min(area.width) {
                let flag = flags[usize::from(y) * usize::from(w) + usize::from(x)];
                if flag == 0 {
                    continue;
                }
                let Some(cell) = canvas.cells.get_mut(area.x + x, area.y + y) else {
                    continue;
                };
                *cell = if flag == TOP | BOTTOM {
                    Cell {
                        ch: hatch,
                        fg: roles.overlay1,
                        bg: roles.surface1,
                        ..Cell::default()
                    }
                } else {
                    mask::masked(*cell, flag, roles.surface1, halves)
                };
            }
        }
        for tile in map.tiles() {
            let open_rows = matches!(tile.kind, DrawnKind::Leaf | DrawnKind::Box { .. });
            if !open_rows || !self.ranges.contains_key(&tile.id) {
                continue;
            }
            let top = tile.rect.y.div_ceil(2);
            let rows = tile.rect.y.midpoint(tile.rect.h);
            let word = " freed ";
            let wide = u16::try_from(word.len()).unwrap_or(u16::MAX);
            if rows <= top || tile.rect.w < wide {
                continue;
            }
            let x = area.x + tile.rect.x + (tile.rect.w - wide) / 2;
            let y = area.y + top + rows.saturating_sub(top).saturating_sub(1) / 2;
            if y < area.bottom() {
                canvas.spans(x, y, x + wide, &[Span::new(word, roles.text)]);
            }
        }
    }
}

/// How a size is printed in the pane: as `clean` prints it, which the
/// binary's `--si` and `--bytes` choose.
pub type SizeText<'a> = dyn Fn(u64) -> String + 'a;

/// What the pane holds.
#[derive(Debug)]
enum State {
    /// The plan is being made beside the viewer, under this number; setting
    /// `stop` gives it up.
    Measuring { serial: u64, stop: Arc<AtomicBool> },
    /// A plan waiting for the answer.
    Planned(Box<Plan>),
    /// `yes` was typed to `shown`: the plan is being made again beside the
    /// viewer, under the pane's number, before anything moves; setting
    /// `stop` gives it up.
    Checking {
        serial: u64,
        stop: Arc<AtomicBool>,
        shown: Box<Plan>,
    },
    /// The plan made again frees other than the plan answered, past 1%:
    /// nothing moved.
    Drifted(Box<Plan>, Drift),
    /// The plan acted on, with what happened: the pane stays open only when
    /// something failed.
    Acted(Box<Plan>, CleanOutcome),
    /// No plan could be made: why.
    Unplanned(String),
}

/// The mark pane: the plan of the marks, and the answer being typed.
#[derive(Debug)]
pub struct Pane {
    /// The marked ids, in the plan's order.
    ids: Vec<u32>,
    state: State,
    /// What has been typed.
    input: String,
    /// The pane's number, which its plans' answers carry back.
    serial: u64,
    /// What the plan is made of, to make it again after `yes`; none when
    /// no plan could start.
    again: Option<Again>,
    /// Set when the plan made again has acted, until the viewer takes what
    /// moved ([`Pane::moved`]).
    unreported: bool,
}

/// What a pane's plan is made of: the saved scan, the marks' paths and the
/// cache rules.
#[derive(Debug)]
struct Again {
    file: PathBuf,
    paths: Vec<Vec<u8>>,
    caches: Caches,
}

/// What the viewer says when the answer was not `yes`: the pane has
/// closed, as `clean` asks once.
pub const DECLINED: &str = "the answer was not yes, so nothing was moved";

/// What `⏎` in the pane came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// Nothing: the pane asks nothing (a plan with a refused item, one
    /// that could not be made, one acted on already).
    Unasked,
    /// The answer was not `yes`: nothing moved, and the pane closes.
    Declined,
    /// `yes`: the plan is to be made again before anything moves
    /// ([`Pane::check`]).
    Confirmed,
}

/// What `yes` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Moved {
    /// The ids moved to the Trash.
    pub ids: Vec<u32>,
    /// The line `clean` prints for it.
    pub line: String,
    /// The bytes moved.
    pub bytes: u64,
}

/// `n` things, the noun in the plural past one, as `clean` counts them.
fn count(n: usize, noun: &str) -> String {
    format!(
        "{} {noun}{}",
        thousands(n as u64),
        if n == 1 { "" } else { "s" }
    )
}

/// `text` with its control characters written out, as the output layer
/// prints a path on one line.
fn printable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_control() {
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    out
}

/// One plan row's cell for each column, as `clean`'s table prints them.
fn row(item: &PlanItem, size: &SizeText<'_>) -> [String; 4] {
    let action = match (item.reason, item.outcome) {
        (Some(reason), _) => format!("refused: {}", reason.replace('_', " ")),
        (None, Some(outcome)) => outcome.to_owned(),
        (None, None) => item.action.to_owned(),
    };
    [
        action,
        size(item.allocated_bytes),
        item.frees_bytes.map_or_else(|| "-".to_owned(), size),
        printable(&item.path),
    ]
}

/// The columns of `clean`'s table.
const COLUMNS: [&str; 4] = ["action", "size", "frees", "path"];

/// The width of each right-aligned column of the table.
fn widths(rows: &[[String; 4]]) -> [usize; 3] {
    let mut widths = [0usize; 3];
    for (c, width) in widths.iter_mut().enumerate() {
        *width = rows
            .iter()
            .map(|row| row[c].chars().count())
            .chain([COLUMNS[c].chars().count()])
            .max()
            .unwrap_or(0);
    }
    widths
}

/// The right-aligned columns of a row, as the grid prints them, up to the
/// last column.
fn left_of_path(cells: [&str; 3], widths: [usize; 3]) -> String {
    let mut out = String::new();
    for (c, cell) in cells.iter().enumerate() {
        let _ = write!(out, "{cell:>width$}  ", width = widths[c]);
    }
    out
}

/// A row of the table: its first three columns, and its path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRow {
    /// The action, size and frees columns, each with its two spaces.
    pub columns: String,
    /// The path, whole.
    pub path: String,
}

impl PlanRow {
    /// The row as `clean` prints it, whole.
    #[cfg(test)]
    #[must_use]
    pub fn whole(&self) -> String {
        format!("{}{}", self.columns, self.path)
    }
}

/// The plan as `clean` prints it: the table's rows (the header first) and
/// the line under it.
#[must_use]
pub fn plan_rows(plan: &CleanPlan, size: &SizeText<'_>) -> (Vec<PlanRow>, String) {
    let cells: Vec<[String; 4]> = plan.items.iter().map(|item| row(item, size)).collect();
    let widths = widths(&cells);
    let mut rows = Vec::with_capacity(cells.len() + 1);
    rows.push(PlanRow {
        columns: left_of_path([COLUMNS[0], COLUMNS[1], COLUMNS[2]], widths),
        path: COLUMNS[3].to_owned(),
    });
    for cell in &cells {
        rows.push(PlanRow {
            columns: left_of_path([&cell[0], &cell[1], &cell[2]], widths),
            path: cell[3].clone(),
        });
    }
    (rows, plan_line(plan, size))
}

/// The line under the table: what the plan would move and what it frees.
fn plan_line(plan: &CleanPlan, size: &SizeText<'_>) -> String {
    let refused = refused_count(plan);
    let mut line = format!(
        "{} to move to the Trash: {} on disk, {} freed once the Trash is emptied",
        count(plan.items.len() - refused, "item"),
        size(plan.total_allocated_bytes),
        size(plan.total_frees_bytes),
    );
    if refused > 0 {
        let _ = write!(line, " · {} refused", thousands(refused as u64));
    }
    line
}

/// The plan's refused items.
fn refused_count(plan: &CleanPlan) -> usize {
    plan.items
        .iter()
        .filter(|item| item.action == "refused")
        .count()
}

/// Moves what `plan` holds to the Trash, as `yes` asked
/// ([`clean_execute`](duscope_core::clean::clean_execute)).
#[cfg(not(test))]
fn trash(plan: &mut Plan) -> CleanOutcome {
    duscope_core::clean::clean_execute(plan)
}

/// In this crate's tests, nothing moves: they run in the caller's own
/// environment, which `TestEnv` never changes, so the Trash would be the
/// real one. A test that reaches the move fails here instead; the moves
/// are tested through the binary, in `duscope/tests/pty`.
#[cfg(test)]
fn trash(plan: &mut Plan) -> CleanOutcome {
    panic!(
        "a test of the viewer reached the move of {} items, which would go to the real Trash",
        plan.plan.items.len()
    )
}

/// The line `clean` prints once it has moved them.
fn moved_line(outcome: &CleanOutcome, size: &SizeText<'_>) -> String {
    let mut line = format!(
        "moved {} to the Trash, {} (not yet freed)",
        count(
            usize::try_from(outcome.trashed_count).unwrap_or(usize::MAX),
            "item"
        ),
        size(outcome.trashed_bytes)
    );
    if outcome.failed_count > 0 {
        let _ = write!(line, " · {} not moved", thousands(outcome.failed_count));
    }
    line
}

/// The question `clean` asks on a terminal, the pane's as well.
const QUESTION: &str = "Type yes to move them to the Trash: ";

/// What `clean` warns of a plan whose `changed` items changed since the
/// saved scan, so that it measured them from the tree; none when none did.
fn changed_note(changed: usize) -> Option<String> {
    (changed > 0).then(|| {
        format!(
            "{} changed since the saved scan, so the plan measured {} from the tree",
            count(changed, "item"),
            if changed == 1 { "it" } else { "them" }
        )
    })
}

/// What `clean` warns of a plan with `unread` items it could not read
/// whole; none when there are none.
fn unread_note(unread: usize) -> Option<String> {
    (unread > 0).then(|| {
        format!(
            "{} could not be read whole, so what {} is not known",
            count(unread, "item"),
            if unread == 1 { "it frees" } else { "they free" },
        )
    })
}

/// What a plan with a refused item says: `clean` moves nothing either.
fn refused_note(plan: &CleanPlan) -> String {
    let refused = refused_count(plan);
    format!(
        "{} of the {} items cannot be moved to the Trash, so nothing is moved: unmark {}",
        thousands(refused as u64),
        thousands(plan.items.len() as u64),
        if refused == 1 {
            "it with d"
        } else {
            "them with d"
        }
    )
}

/// Everything the pane shows: built from a state, so that a test can look
/// at any of them.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Body {
    /// How many entries the pane is about.
    count: usize,
    /// The table, its header first.
    rows: Vec<PlanRow>,
    /// The lines under it, each with its colour.
    under: Vec<(String, Color)>,
    /// The answer typed so far, when the pane asks for one.
    answer: Option<String>,
}

impl Body {
    /// A plan waiting for its answer: its table and the line under it, and
    /// the question if it moves anything and refuses nothing.
    pub(crate) fn planned(
        plan: &CleanPlan,
        count: usize,
        input: &str,
        size: &SizeText<'_>,
        roles: &Roles,
    ) -> Body {
        let (rows, line) = plan_rows(plan, size);
        let refused = !plan_acts(plan, false);
        let mut under = vec![(line, roles.text)];
        if refused {
            under.push((refused_note(plan), roles.red));
        }
        Body {
            count,
            rows,
            under,
            answer: (!refused).then(|| input.to_owned()),
        }
    }

    /// A plan acted on: its table with what happened, each failure and the
    /// line `clean` prints.
    pub(crate) fn acted(
        plan: &CleanPlan,
        outcome: &CleanOutcome,
        count: usize,
        size: &SizeText<'_>,
        roles: &Roles,
    ) -> Body {
        let (rows, _) = plan_rows(plan, size);
        let mut under: Vec<(String, Color)> = plan
            .items
            .iter()
            .filter_map(|item| item.error.as_ref().map(|error| (item, error)))
            .map(|(item, error)| {
                (
                    format!("failed: {}: {}", printable(&item.path), error.message),
                    roles.red,
                )
            })
            .collect();
        under.push((moved_line(outcome, size), roles.text));
        Body {
            count,
            rows,
            under,
            answer: None,
        }
    }

    /// The plan is being made: what is happening and the way out.
    pub(crate) fn measuring(items: usize, roles: &Roles) -> Body {
        Body {
            count: items,
            rows: Vec::new(),
            under: vec![
                (
                    format!("measuring {} on the disk…", count(items, "item")),
                    roles.text,
                ),
                ("Esc gives up, moving nothing".to_owned(), roles.subtext),
            ],
            answer: None,
        }
    }

    /// `yes` was typed: the plan is being made again before anything moves.
    pub(crate) fn checking(items: usize, roles: &Roles) -> Body {
        Body {
            count: items,
            rows: Vec::new(),
            under: vec![
                (
                    format!("measuring {} again before the move…", count(items, "item")),
                    roles.text,
                ),
                ("Esc gives up, moving nothing".to_owned(), roles.subtext),
            ],
            answer: None,
        }
    }

    /// The plan made again after `yes`, which frees other than the plan
    /// answered: its table, its line and what changed.
    pub(crate) fn drifted(
        plan: &CleanPlan,
        drift: &Drift,
        count: usize,
        size: &SizeText<'_>,
        roles: &Roles,
    ) -> Body {
        let (rows, line) = plan_rows(plan, size);
        Body {
            count,
            rows,
            under: vec![
                (line, roles.text),
                (drift.message(size, "moved"), roles.red),
            ],
            answer: None,
        }
    }

    /// No plan could be made.
    pub(crate) fn unplanned(why: &str, count: usize, roles: &Roles) -> Body {
        Body {
            count,
            rows: Vec::new(),
            under: vec![
                (why.to_owned(), roles.red),
                ("nothing was moved".to_owned(), roles.subtext),
            ],
            answer: None,
        }
    }

    /// Draws the pane into `pane`, border included: the table's rows that
    /// fit, a `… n more` row for the rest, the lines under them and the
    /// question.
    pub(crate) fn draw(&self, canvas: &mut Canvas<'_>, pane: Rect) {
        let roles = canvas.pack.roles;
        let ascii = canvas.glyphs == Glyphs::Ascii;
        canvas.fill(pane, roles.base);
        let title = format!("mark pane · {} marked", thousands(self.count as u64));
        canvas.pane(pane, &title, roles.accent);
        let area = inner(pane);
        if area.width < 24 || area.height == 0 {
            return;
        }
        let end = area.right();
        // The table's room: what the lines under it and the question leave
        // of the height, a blank line before those counted.
        let question = usize::from(self.answer.is_some());
        let below = self.under.len() + question;
        let height = usize::from(area.height);
        let more = if self.rows.len() + 1 + below > height {
            self.rows
                .len()
                .saturating_sub(height.saturating_sub(below + 2))
        } else {
            0
        };
        let mut y = area.y;
        for (i, row) in self.rows.iter().take(self.rows.len() - more).enumerate() {
            if y >= area.bottom() {
                break;
            }
            let (color, bold) = if i == 0 {
                (roles.title, true)
            } else {
                (roles.text, false)
            };
            let text = fit_row(canvas, row, area.width);
            let span = if bold {
                Span::bold(text, color)
            } else {
                Span::new(text, color)
            };
            canvas.spans(area.x, y, end, &[span]);
            y += 1;
        }
        if more > 0 && y < area.bottom() {
            let text = format!("… {} more", thousands(more as u64));
            canvas.spans(area.x, y, end, &[Span::new(text, roles.subtext)]);
            y += 1;
        }
        if !self.rows.is_empty() {
            y = (y + 1).min(area.bottom());
        }
        for (text, color) in &self.under {
            if y >= area.bottom() {
                break;
            }
            let shown = canvas.cut(text, area.width);
            canvas.spans(area.x, y, end, &[Span::new(shown, *color)]);
            y += 1;
        }
        if let Some(input) = &self.answer
            && y < area.bottom()
        {
            let cursor = if ascii { "_" } else { "▌" };
            canvas.spans(
                area.x,
                y,
                end,
                &[
                    Span::new(QUESTION, roles.subtext),
                    Span::new(input.as_str(), roles.text),
                    Span::new(cursor, roles.accent),
                ],
            );
        }
    }
}

/// `row` cut to `room`: the columns whole and the path from its left, the
/// end of a long path being what names it.
fn fit_row(canvas: &Canvas<'_>, row: &PlanRow, room: u16) -> String {
    let wide = canvas.width(&row.columns);
    if wide >= room {
        return canvas.cut(&row.columns, room);
    }
    format!("{}{}", row.columns, canvas.cut_left(&row.path, room - wide))
}

impl Pane {
    /// The pane of the marks in `view`, its plan against the saved scan in
    /// `sources` asked of `start` under the number `serial`, or saying why
    /// it cannot be planned. The pane holds the marks as they are now, and
    /// the plan is of the paths they were made with, each at its own path
    /// ([`marked_item`]); none is read from `view` again. After a failed
    /// read of the saved scan nothing is planned, and the pane says why
    /// ([`failed_read`]).
    pub fn open(
        marks: &Marks,
        view: &dyn TreeView,
        sources: &Sources<'_>,
        serial: u64,
        start: Option<&mut Planner<'_>>,
    ) -> Pane {
        let ids = marks.ids();
        let failed = failed_read(view, sources);
        let mut again = None;
        let state = match (failed, sources.index, start) {
            (Some(why), _, _) => State::Unplanned(why),
            (None, None, _) => State::Unplanned(format!(
                "no saved scan holds this map, and clean plans from a saved scan: run duscope \
                 scan --save {}",
                view.root_path().display()
            )),
            (None, Some(_), None) => State::Unplanned("the plan cannot be made here".to_owned()),
            (None, Some((index, _)), Some(start)) => {
                let stop = Arc::new(AtomicBool::new(false));
                let job = PlanJob {
                    serial,
                    file: index.file().to_owned(),
                    paths: marks.paths(),
                    caches: sources.caches.clone(),
                    stop: Arc::clone(&stop),
                    shown: None,
                };
                again = Some(Again {
                    file: job.file.clone(),
                    paths: job.paths.clone(),
                    caches: job.caches.clone(),
                });
                match start(job) {
                    Ok(()) => State::Measuring { serial, stop },
                    Err(why) => State::Unplanned(format!("the plan could not start: {why}")),
                }
            }
        };
        Pane {
            ids,
            state,
            input: String::new(),
            serial,
            again,
            unreported: false,
        }
    }

    /// Takes `planned` if it is the plan this pane is measuring, or making
    /// again after `yes`; a plan given up on, whose pane has gone, is
    /// nobody's. True when it landed. The plan made again acts when what it
    /// frees lies within 1% of what the plan answered freed, and otherwise
    /// moves nothing and stands with what changed ([`Plan::drift`]).
    pub fn land(&mut self, planned: Planned) -> bool {
        let ours = match &self.state {
            State::Measuring { serial, .. } | State::Checking { serial, .. } => {
                *serial == planned.serial
            }
            _ => false,
        };
        if !ours {
            return false;
        }
        let state = std::mem::replace(&mut self.state, State::Unplanned(String::new()));
        self.state = match (state, planned.plan) {
            (State::Checking { shown, .. }, Ok(mut now)) => {
                if let Some(drift) = shown.drift(&now, None) {
                    State::Drifted(now, drift)
                } else {
                    let outcome = trash(&mut now);
                    self.unreported = true;
                    State::Acted(now, outcome)
                }
            }
            (_, Ok(plan)) => State::Planned(plan),
            (_, Err(why)) => State::Unplanned(why),
        };
        true
    }

    /// Whether `yes` is what the pane is waiting for: a plan with nothing
    /// refused and something to move ([`Plan::acts`]), as the pane draws it
    /// ([`Body::planned`]).
    fn asks(&self) -> bool {
        matches!(&self.state, State::Planned(plan) if plan.acts(false))
    }

    /// A character typed into the answer; true when it counted.
    pub fn typed(&mut self, c: char) -> bool {
        if self.asks() && self.input.chars().count() < 16 {
            self.input.push(c);
            return true;
        }
        false
    }

    /// `⌫` in the answer.
    pub fn delete(&mut self) -> bool {
        self.input.pop().is_some()
    }

    /// `⏎`: [`Answer::Confirmed`] when the answer is `yes` in full, and only
    /// then, when the viewer makes the plan again ([`Pane::check`]) and
    /// moves what it holds once that lands; any other answer is
    /// [`Answer::Declined`], and the viewer closes the pane: the question is
    /// asked once, as `clean` asks it. Nothing moves here, so `_size`, the
    /// size text of what moved, goes to [`Pane::moved`] instead.
    pub fn answer(&mut self, _size: &SizeText<'_>) -> Answer {
        if !self.asks() {
            return Answer::Unasked;
        }
        let yes = self.input == "yes";
        self.input.clear();
        if yes {
            Answer::Confirmed
        } else {
            Answer::Declined
        }
    }

    /// After `yes`: the plan made again beside the viewer, asked of
    /// `start` under the pane's number, before anything moves. The pane
    /// measures meanwhile, and `Esc` gives it up. A pane that does not ask
    /// starts nothing.
    pub fn check(&mut self, start: Option<&mut Planner<'_>>) {
        if !self.asks() {
            return;
        }
        let State::Planned(shown) =
            std::mem::replace(&mut self.state, State::Unplanned(String::new()))
        else {
            return;
        };
        let stop = Arc::new(AtomicBool::new(false));
        let started = match (&self.again, start) {
            (Some(again), Some(start)) => start(PlanJob {
                serial: self.serial,
                file: again.file.clone(),
                paths: again.paths.clone(),
                caches: again.caches.clone(),
                stop: Arc::clone(&stop),
                shown: Some(shown.clone()),
            }),
            _ => Err("the plan cannot be made here".to_owned()),
        };
        self.state = match started {
            Ok(()) => State::Checking {
                serial: self.serial,
                stop,
                shown,
            },
            Err(why) => State::Unplanned(format!(
                "the plan could not be made again before the move: {why}"
            )),
        };
    }

    /// What the plan made again after `yes` moved, once, when it has acted:
    /// the ids moved, `clean`'s line for it in `size`'s units, and the
    /// bytes.
    pub fn moved(&mut self, size: &SizeText<'_>) -> Option<Moved> {
        if !self.unreported {
            return None;
        }
        let State::Acted(plan, outcome) = &self.state else {
            return None;
        };
        let ids = plan
            .plan
            .items
            .iter()
            .zip(&self.ids)
            .filter(|(item, _)| item.outcome == Some("trashed"))
            .map(|(_, &id)| id)
            .collect();
        let moved = Moved {
            ids,
            line: moved_line(outcome, size),
            bytes: outcome.trashed_bytes,
        };
        self.unreported = false;
        Some(moved)
    }

    /// Whether the pane should stay open after it acted: an item failed.
    #[must_use]
    pub fn stays_open(&self) -> bool {
        matches!(&self.state, State::Acted(_, outcome) if outcome.failed_count > 0)
    }

    /// Draws the pane over `pane`, border included.
    pub fn draw(&self, canvas: &mut Canvas<'_>, pane: Rect, size: &SizeText<'_>) {
        let roles = canvas.pack.roles;
        let count = self.ids.len();
        let body = match &self.state {
            State::Planned(plan) => {
                let mut body = Body::planned(&plan.plan, count, &self.input, size, &roles);
                let notes = [
                    changed_note(plan.changed_count()),
                    unread_note(plan.unread_count()),
                ];
                for note in notes.into_iter().flatten().rev() {
                    body.under.insert(1, (note, roles.subtext));
                }
                body
            }
            State::Measuring { .. } => Body::measuring(count, &roles),
            State::Checking { .. } => Body::checking(count, &roles),
            State::Drifted(plan, drift) => Body::drifted(&plan.plan, drift, count, size, &roles),
            State::Acted(plan, outcome) => Body::acted(&plan.plan, outcome, count, size, &roles),
            State::Unplanned(why) => Body::unplanned(why, count, &roles),
        };
        body.draw(canvas, pane);
    }
}

impl Drop for Pane {
    /// A pane that goes while it measures, or measures again after `yes`,
    /// gives its plan up: the walks stop within a directory per worker, and
    /// nothing moves.
    fn drop(&mut self) {
        if let State::Measuring { stop, .. } | State::Checking { stop, .. } = &self.state {
            stop.store(true, Ordering::Relaxed);
        }
    }
}

/// Starts a plan beside the viewer: `Ok` when it started, or why not. What
/// it starts delivers [`PlanJob::run`]'s answer as
/// [`Input::Planned`](crate::Input::Planned).
pub type Planner<'a> = Box<dyn FnMut(PlanJob) -> Result<(), String> + 'a>;

/// The plan of the marks when the pane opened, to be made on another
/// thread: it holds everything it needs, the path of the saved scan rather
/// than the viewer's open [`Index`], whose connection stays on the viewer's
/// thread.
#[derive(Debug)]
pub struct PlanJob {
    /// The pane's number, which the answer carries back.
    serial: u64,
    /// The saved scan.
    file: PathBuf,
    /// The marks' absolute paths, as they were marked, in the pane's order.
    paths: Vec<Vec<u8>>,
    /// The cache rules.
    caches: Caches,
    /// Set when the pane goes.
    stop: Arc<AtomicBool>,
    /// The plan answered `yes`, when this is that plan made again.
    shown: Option<Box<Plan>>,
}

impl PlanJob {
    /// Whether the pane that asked has gone.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Makes the plan, reading the saved scan through a connection of its
    /// own and the environment through `env`. Each mark is planned at its
    /// own path (`marked_item`), and a mark whose folder leads elsewhere
    /// now fails the plan, as a changed item from a handle fails `clean`'s.
    /// The saved scan holds no entry's inode, so the plan checks what is at
    /// the path as it runs, as `clean` does for a path. A read of the file
    /// that fails fails the plan, and goes back with it for the viewer to
    /// keep (`keep_failed_read`).
    ///
    /// The plan made again after `yes` ([`clean_recheck_until`]) plans each
    /// mark at its own path as the plan answered held it: one whose folder
    /// leads elsewhere now is no longer what that plan saw, and is not moved.
    #[must_use]
    pub fn run(self, env: &dyn Fn(&str) -> Option<OsString>) -> Planned {
        let query = ExplainQuery {
            caches: &self.caches,
            env,
        };
        let items: Result<Vec<CleanItem>, String> = match &self.shown {
            None => self.paths.iter().map(|path| marked_item(path)).collect(),
            Some(_) => Ok(self
                .paths
                .iter()
                .map(|path| CleanItem {
                    path: PathBuf::from(OsStr::from_bytes(path)),
                    handle: None,
                })
                .collect()),
        };
        let mut failed = None;
        let plan = items.and_then(|items| {
            self.plan(&items, &query).map(Box::new).map_err(|e| {
                let why = e.to_string();
                if matches!(e, CoreError::IndexCorrupt { .. }) {
                    failed = Some(e);
                }
                why
            })
        });
        Planned {
            serial: self.serial,
            plan,
            failed,
        }
    }

    /// The plan of `items` against the saved scan, opened again: its error
    /// where a read of the file fails, whether the read returned it or the
    /// index kept it and read the entry as empty, which would price the item
    /// from nothing.
    ///
    /// The failure the connection kept is asked for on every return, the
    /// plan's own errors included, and wins over them: a plan stopped once
    /// its pane has gone (`PlanStopped`) may have met a failed read first.
    ///
    /// Every plan the pane makes goes through here, a plan made again
    /// before acting included (after `yes`, say), so that a read of the
    /// saved scan that fails fails it and goes back to be kept as the
    /// viewer's. `clean_plan_until` stays public, as the `clean` verb plans
    /// with it too, so nothing but this rule keeps the pane from calling it
    /// on its own: a plan that did would miss the failure its connection
    /// keeps. A plan made again or a check made again after `yes` keeps
    /// the same rule: it asks for its connection's failure whatever it
    /// returns, stopped or refused included.
    fn plan(&self, items: &[CleanItem], query: &ExplainQuery<'_>) -> Result<Plan, CoreError> {
        let index = Index::open(&self.file)?;
        let plan = match &self.shown {
            None => clean_plan_until(items, &index, query, Method::Trash, &self.stop),
            Some(shown) => clean_recheck_until(shown, items, &index, query, &self.stop),
        };
        match index.failure() {
            Some(message) => Err(CoreError::IndexCorrupt {
                file: index.file().display().to_string(),
                message,
                budget_cut: index.budget_cut(),
            }),
            None => plan,
        }
    }
}

/// A plan made beside the viewer, or why it could not be.
#[derive(Debug)]
pub struct Planned {
    serial: u64,
    plan: Result<Box<Plan>, String>,
    /// The failed read of the saved scan that failed the plan, if one did.
    failed: Option<CoreError>,
}

impl Planned {
    /// Takes the failed read of the saved scan the plan met, if it met
    /// one: the viewer keeps it as its own (`keep_failed_read`), whether
    /// or not the pane that asked is still there.
    pub fn take_failed_read(&mut self) -> Option<CoreError> {
        self.failed.take()
    }

    /// The number of the pane that asked for the plan.
    pub(crate) fn serial(&self) -> u64 {
        self.serial
    }
}

/// The item to plan for the mark at `path`, absolute as the scan names it,
/// or why there is none. `clean` plans a path it is given with every
/// symbolic link above its last component resolved; a mark names an entry
/// of the scan, not a path to follow, so it is planned at its own path, and
/// only while its folder still resolves to itself. A folder that leads
/// elsewhere (replaced by a link since the scan, or a link the scan
/// followed) would put another entry in the plan, `other/b.bin` for a mark
/// on `dir/b.bin` once `dir` is a link to `other`, and the freed tile on the
/// mark: the mark fails the plan instead, as a changed item from a handle
/// fails `clean`'s (`path_changed`).
fn marked_item(path: &[u8]) -> Result<CleanItem, String> {
    let path = PathBuf::from(OsStr::from_bytes(path));
    if let Some(parent) = path.parent() {
        let real = resolve_path(Path::new("/"), parent).real;
        if real != parent {
            return Err(format!(
                "the folder of a mark leads elsewhere now: {} leads to {}",
                parent.display(),
                real.display()
            ));
        }
    }
    Ok(CleanItem { path, handle: None })
}

#[cfg(test)]
mod tests;
