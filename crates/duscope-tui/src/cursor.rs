//! The cursor: where it is (the selected path and the zoom), how the
//! navigation keys move it, and how the map marks it.
//!
//! - `↑↓←→` and `hjkl` move to the neighbouring tile at the same depth by
//!   the beam rule ([`beam`]): of the tiles in the cursor's block (its
//!   siblings', and the pool's), those beyond the cursor's edge are the
//!   candidates; those overlapping the cursor on the other axis win, then
//!   the nearest edge, then the nearest centre on the other axis. With no
//!   candidate (the cursor at its block's edge) the cursor stays. A pool
//!   (`+N small`) is a tile like the others: the cursor lands on the
//!   largest entry in it.
//! - `⏎` descends, `⌫` and `Esc` ascend the path ([`crate::path`]); at the
//!   map's root `⌫` zooms out one step to reach the parent.
//! - `z` zooms to the folder under the cursor (a file's folder) and the
//!   cursor goes into it, `Z` zooms out one step and `0` all the way, each
//!   putting back the cursor `z` found ([`crate::zoom`]).
//! - `g`/`Home` and `G`/`End` jump to the first and last sibling, and
//!   `PgUp`/`PgDn` move a page of them, in the siblings pane's order
//!   (largest first, or the `s` sort); the siblings pane reaches entries
//!   too small to draw.
//!
//! With the siblings pane focused and in the list view the arrows move
//! along that same order ([`Cursor::step`]); a mask leaves out of the
//! spatial moves the tiles it hides, and the beam then reads the block as
//! if they were not laid out ([`block_beam`]), so that the arrows reach
//! every tile it shows.
//!
//! The cursor is an accent outline around its tile, with an accent tag
//! carrying `name · size` on the tile's top edge when the tile is at least
//! 8×2 cells; a tile under 2×2 cells is filled with the accent instead. An
//! entry without a tile of its own is marked on the tile that holds it.
//! The borders and titles of the cursor's ancestors, where they are boxes,
//! take the link colour.
//!
//! With `--treemap pixels` the map shown is the picture, laid out in
//! pixels: the arrows move among its tiles ([`Cursor::show`]), and the
//! viewer draws the outlines into the picture ([`Cursor::marks`]).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use duscope_treemap::Rect;
use duscope_treemap::paint::{DrawnKind, Glyphs, Kept, compact};
use ratatui_core::layout::Rect as Area;

use crate::mouse;
use crate::panes::Context;
use crate::path::Path;
use crate::views::{Sort, Viewing};
use crate::widgets::{Canvas, Span};
use crate::zoom::{Layouts, Map, Mark, Zoom};

/// The siblings `PgUp` and `PgDn` move by: the rows the siblings pane
/// lists.
pub const PAGE: usize = 9;

/// A direction of the spatial move.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    /// `↑`, `k`.
    Up,
    /// `↓`, `j`.
    Down,
    /// `←`, `h`.
    Left,
    /// `→`, `l`.
    Right,
}

impl Dir {
    /// The four.
    #[cfg(test)]
    pub const ALL: [Dir; 4] = [Dir::Up, Dir::Down, Dir::Left, Dir::Right];
}

/// What a navigation key asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nav {
    /// The spatial move.
    Move(Dir),
    /// `⏎`: down the path.
    Open,
    /// `⌫`, `Esc`: up the path.
    Up,
    /// `z`: zoom to the cursor.
    Zoom,
    /// `Z`: zoom out one step.
    Out,
    /// `0`: zoom out all the way.
    Reset,
    /// `g`, `Home`: the first sibling.
    First,
    /// `G`, `End`: the last sibling.
    Last,
    /// `PgUp`: a page of siblings back.
    PageUp,
    /// `PgDn`: a page of siblings on.
    PageDown,
}

/// A step along a list: the siblings pane's, or a table's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// The row before.
    Prev,
    /// The row after.
    Next,
    /// The first row.
    First,
    /// The last row.
    Last,
    /// This many rows back.
    PageUp(usize),
    /// This many rows on.
    PageDown(usize),
}

impl Step {
    /// The row a list of `len` rows moves to from the cursor's row `at`, if
    /// it has one (none: the cursor is not listed); `None` for an empty
    /// list.
    #[must_use]
    pub fn from(self, at: Option<usize>, len: usize) -> Option<usize> {
        let end = len.checked_sub(1)?;
        Some(match (self, at) {
            (Step::First, _) | (Step::Next | Step::PageDown(_), None) => 0,
            (Step::Last, _) | (Step::Prev | Step::PageUp(_), None) => end,
            (Step::Prev, Some(i)) => i.saturating_sub(1),
            (Step::Next, Some(i)) => (i + 1).min(end),
            (Step::PageUp(page), Some(i)) => i.saturating_sub(page),
            (Step::PageDown(page), Some(i)) => (i + page).min(end),
        })
    }

    /// The step `nav` asks for along a list, with `page` rows to a page;
    /// `None` for a key that is not a step.
    #[must_use]
    pub fn of(nav: Nav, page: usize) -> Option<Step> {
        Some(match nav {
            Nav::Move(Dir::Up) => Step::Prev,
            Nav::Move(Dir::Down) => Step::Next,
            Nav::First => Step::First,
            Nav::Last => Step::Last,
            Nav::PageUp => Step::PageUp(page),
            Nav::PageDown => Step::PageDown(page),
            _ => return None,
        })
    }
}

/// The beam rule: where the cursor on `from` goes moving `dir`, of the
/// `candidates` (an index and a rectangle each, in half-cell units): the
/// candidates lie wholly beyond `from`'s edge in `dir`; one overlapping
/// `from` on the other axis wins over one that does not, then the one
/// whose near edge is nearest, then the one whose centre on the other axis
/// is nearest `from`'s, then the first. `None`, and the cursor stays, when
/// nothing lies beyond the edge. Empty rectangles are not drawn and are no
/// candidates.
#[must_use]
pub fn beam(
    from: Rect,
    dir: Dir,
    candidates: impl IntoIterator<Item = (usize, Rect)>,
) -> Option<usize> {
    beam_edges(
        Edges::of(from),
        dir,
        candidates.into_iter().map(|(i, r)| (i, Edges::of(r))),
    )
}

/// [`beam`] over rectangles given by their edges.
fn beam_edges(
    from: Edges,
    dir: Dir,
    candidates: impl IntoIterator<Item = (usize, Edges)>,
) -> Option<usize> {
    // Along the move and across it, as (start, end) spans.
    let spans = |e: Edges| match dir {
        Dir::Left | Dir::Right => (e.span(Axis::X), e.span(Axis::Y)),
        Dir::Up | Dir::Down => (e.span(Axis::Y), e.span(Axis::X)),
    };
    let (along, across) = spans(from);
    let mut best: Option<((bool, u64, u64), usize)> = None;
    for (i, edges) in candidates {
        if edges.is_empty() {
            continue;
        }
        let (c_along, c_across) = spans(edges);
        // How far its near edge is past the cursor's edge.
        let gap = match dir {
            Dir::Right | Dir::Down => c_along.0.checked_sub(along.1),
            Dir::Left | Dir::Up => along.0.checked_sub(c_along.1),
        };
        let Some(gap) = gap else { continue };
        let overlaps = c_across.0 < across.1 && across.0 < c_across.1;
        // Centres doubled, to stay whole.
        let off = (c_across.0 + c_across.1).abs_diff(across.0 + across.1);
        let key = (!overlaps, gap, off);
        if best.is_none_or(|(k, _)| key < k) {
            best = Some((key, i));
        }
    }
    best.map(|(_, i)| i)
}

/// Where the cursor on tile `from` of a block goes moving `dir`, of the
/// block's `tiles` (an index, a rectangle in half-cell units, and whether
/// the mask shows it): the beam rule over the shown tiles. Where the mask
/// hides some, over the block laid out again without them
/// ([`collapsed`]), so that a hidden tile between two shown ones does not
/// keep them apart: every shown tile is then reached by arrows from every
/// other. With nothing hidden it is [`beam`] over the block as drawn.
#[must_use]
pub fn block_beam(tiles: &[(usize, Rect, bool)], from: usize, dir: Dir) -> Option<usize> {
    let rect = tiles.iter().find(|t| t.0 == from)?.1;
    if tiles.iter().all(|t| t.2) {
        let others = tiles.iter().filter(|t| t.0 != from).map(|t| (t.0, t.1));
        return beam(rect, dir, others);
    }
    // The cursor's own tile stays, hidden or not: it is where the move
    // starts.
    let kept: Vec<(usize, Rect, bool)> = tiles
        .iter()
        .map(|&(i, rect, shown)| (i, rect, shown || i == from))
        .collect();
    let laid = collapsed(&kept);
    let edges = laid.iter().find(|t| t.0 == from)?.1;
    beam_edges(edges, dir, laid.iter().copied().filter(|t| t.0 != from))
}

/// The units of [`collapsed`]'s layout to a half cell: room to share a
/// strip's length among what is left of it, rounding down, and keep every
/// tile some of it.
const FINE: u64 = 1 << 20;

/// An axis of the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Axis {
    X,
    Y,
}

impl Axis {
    fn other(self) -> Axis {
        match self {
            Axis::X => Axis::Y,
            Axis::Y => Axis::X,
        }
    }
}

/// A rectangle by its edges, in any unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Edges {
    x: (u64, u64),
    y: (u64, u64),
}

impl Edges {
    fn of(r: Rect) -> Edges {
        let (x, y) = (u64::from(r.x), u64::from(r.y));
        Edges {
            x: (x, x + u64::from(r.w)),
            y: (y, y + u64::from(r.h)),
        }
    }

    /// Its start and end on `axis`.
    fn span(self, axis: Axis) -> (u64, u64) {
        match axis {
            Axis::X => self.x,
            Axis::Y => self.y,
        }
    }

    /// With `span` on `axis` and `other` on the other.
    fn with(axis: Axis, span: (u64, u64), other: (u64, u64)) -> Edges {
        match axis {
            Axis::X => Edges { x: span, y: other },
            Axis::Y => Edges { x: other, y: span },
        }
    }

    fn is_empty(self) -> bool {
        self.x.0 >= self.x.1 || self.y.0 >= self.y.1
    }

    /// What bounds them all.
    fn around(all: &[(usize, Edges, bool)]) -> Edges {
        let mut out = all.first().map_or(
            Edges {
                x: (0, 0),
                y: (0, 0),
            },
            |t| t.1,
        );
        for &(_, e, _) in all {
            out.x = (out.x.0.min(e.x.0), out.x.1.max(e.x.1));
            out.y = (out.y.0.min(e.y.0), out.y.1.max(e.y.1));
        }
        out
    }
}

/// A block's `tiles` (an index, a rectangle, and whether it is shown) laid
/// out again as if those not shown were not there, for the beam under a
/// mask: the shown tiles, by their edges in [`FINE`] units of a half cell.
/// Where a line cuts the block across, from edge to edge, the tiles between
/// two such cuts are a strip; a strip of tiles none of which is shown is
/// taken out, and the strips left share its room in proportion to their
/// lengths; within each strip the same again, its cuts the other way. The
/// map's blocks are cut so all the way down (squarify lays out strips, the
/// pool one more), so the shown tiles fill the block, touching where a
/// hidden tile kept them apart; a part no line cuts keeps its tiles where
/// they lie. With every tile shown it is the block as drawn, scaled.
fn collapsed(tiles: &[(usize, Rect, bool)]) -> Vec<(usize, Edges)> {
    let all: Vec<(usize, Edges, bool)> = tiles
        .iter()
        .map(|&(i, rect, shown)| (i, Edges::of(rect), shown))
        .collect();
    let from = Edges::around(&all);
    let to = Edges {
        x: (from.x.0 * FINE, from.x.1 * FINE),
        y: (from.y.0 * FINE, from.y.1 * FINE),
    };
    let mut out = Vec::new();
    place(all, from, to, &mut out);
    out
}

/// Lays `tiles`, bounded by `from`, into `to` ([`collapsed`]).
fn place(tiles: Vec<(usize, Edges, bool)>, from: Edges, to: Edges, out: &mut Vec<(usize, Edges)>) {
    if !tiles.iter().any(|t| t.2) {
        return;
    }
    if let [(i, _, _)] = tiles.as_slice() {
        out.push((*i, to));
        return;
    }
    for axis in [Axis::X, Axis::Y] {
        let all = strips(&tiles, axis);
        if all.len() < 2 {
            continue;
        }
        // The strips that hold a shown tile, each with its bounds.
        let strips: Vec<_> = all
            .into_iter()
            .filter(|strip| strip.iter().any(|t| t.2))
            .map(|strip| {
                let around = Edges::around(&strip);
                (strip, around)
            })
            .collect();
        let length = |e: Edges| e.span(axis).1 - e.span(axis).0;
        let total: u64 = strips.iter().map(|s| length(s.1)).sum();
        if total == 0 {
            continue;
        }
        let other = axis.other();
        let (start, end) = to.span(axis);
        let mut at = 0;
        for (strip, around) in strips {
            let first = share(start, end, at, total);
            at += length(around);
            let last = share(start, end, at, total);
            let (lo, hi) = around.span(other);
            let across = (map_to(from, to, other, lo), map_to(from, to, other, hi));
            place(strip, around, Edges::with(axis, (first, last), across), out);
        }
        return;
    }
    // No line cuts it: each shown tile where it lies.
    for (i, e, shown) in tiles {
        if shown {
            out.push((
                i,
                Edges {
                    x: (
                        map_to(from, to, Axis::X, e.x.0),
                        map_to(from, to, Axis::X, e.x.1),
                    ),
                    y: (
                        map_to(from, to, Axis::Y, e.y.0),
                        map_to(from, to, Axis::Y, e.y.1),
                    ),
                },
            ));
        }
    }
}

/// The strips of `tiles` along `axis`: the runs between the lines that cut
/// across them all, in order.
fn strips(tiles: &[(usize, Edges, bool)], axis: Axis) -> Vec<Vec<(usize, Edges, bool)>> {
    let mut sorted = tiles.to_vec();
    sorted.sort_by_key(|t| t.1.span(axis));
    let mut out: Vec<Vec<(usize, Edges, bool)>> = Vec::new();
    let mut reach = 0;
    for tile in sorted {
        let (lo, hi) = tile.1.span(axis);
        match out.last_mut() {
            Some(strip) if lo < reach => strip.push(tile),
            _ => out.push(vec![tile]),
        }
        reach = reach.max(hi);
    }
    out
}

/// The point `part` of `whole` along `start..end`, rounded down.
fn share(start: u64, end: u64, part: u64, whole: u64) -> u64 {
    let into = u128::from(end - start) * u128::from(part) / u128::from(whole.max(1));
    start + u64::try_from(into).unwrap_or(end - start)
}

/// Where `at`, on `axis` of `from`, lies on that axis of `to`.
fn map_to(from: Edges, to: Edges, axis: Axis, at: u64) -> u64 {
    let (f0, f1) = from.span(axis);
    let (t0, t1) = to.span(axis);
    if f1 == f0 {
        t0
    } else {
        share(t0, t1, at - f0, f1 - f0)
    }
}

/// A cursor as paths, to carry across a reload: see [`Cursor::paths`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CursorPaths {
    /// Each zoom's root and the cursor it replaced.
    pub zooms: Vec<(Vec<u8>, Vec<u8>)>,
    /// The selection.
    pub selected: Vec<u8>,
}

/// The entry of `view` at the relative path `rel` (`/`-separated), if there
/// is one.
#[must_use]
pub fn lookup(view: &dyn duscope_core::query::TreeView, rel: &[u8]) -> Option<u32> {
    let mut at = 0;
    if rel.is_empty() {
        return Some(0);
    }
    for name in rel.split(|&b| b == b'/') {
        let node = view.node(at);
        at = duscope_core::query::children(view, &node)
            .find(|&child| view.name(child).as_ref() == name)?;
    }
    Some(at)
}

/// The deepest entry of `view` on the relative path `rel`: `rel` itself, or
/// the nearest folder above it that is still there.
#[must_use]
pub fn nearest(view: &dyn duscope_core::query::TreeView, rel: &[u8]) -> u32 {
    let mut at = 0;
    if rel.is_empty() {
        return at;
    }
    for name in rel.split(|&b| b == b'/') {
        let node = view.node(at);
        match duscope_core::query::children(view, &node)
            .find(|&child| view.name(child).as_ref() == name)
        {
            Some(next) => at = next,
            None => return at,
        }
    }
    at
}

/// The cursor: the selected path, the zoom, and the maps painted for it.
#[derive(Debug, Default)]
pub struct Cursor {
    path: Path,
    zoom: Zoom,
    /// The maps painted, one per root at the map's size.
    layouts: RefCell<Layouts>,
    /// What the maps painted read, whatever their root, size and colours.
    kept: Kept,
    /// The map's size at the last frame, which the keys move on.
    size: Cell<(u16, u16)>,
    /// With `--treemap pixels`, the picture's tiles at the last frame: the
    /// map shown, which the arrows move on.
    shown: RefCell<Option<Rc<Map>>>,
    /// `t`: the labels on the map's tiles.
    labels: Cell<bool>,
}

impl Cursor {
    /// The cursor on `path`, the map unzoomed.
    #[must_use]
    pub fn new(path: Path) -> Cursor {
        Cursor {
            path,
            ..Cursor::default()
        }
    }

    /// The zoom.
    #[must_use]
    pub fn zoom(&self) -> &Zoom {
        &self.zoom
    }

    /// The entry under the cursor.
    #[must_use]
    pub fn selected(&self) -> u32 {
        self.path.cursor()
    }

    /// The map of the visible root at the size of the last frame, painted
    /// once and kept.
    #[must_use]
    pub fn map(&self, ctx: &Context<'_>) -> Rc<Map> {
        let (w, h) = self.size.get();
        let root = self.zoom.root();
        let labels = self.labels.get();
        self.layouts.borrow_mut().get(root, w, h, || {
            Map::paint_kept(ctx, root, (w, h), labels, &self.kept)
        })
    }

    /// Forgets the maps kept: the colours or the labels changed. The
    /// picture's tiles, kept with the pictures, are forgotten with them.
    /// What the maps read is kept: none of it depends on the colours.
    pub fn forget(&self) {
        self.layouts.borrow_mut().clear();
        *self.shown.borrow_mut() = None;
    }

    /// Turns the labels on the map's tiles on or off.
    pub fn set_labels(&self, labels: bool) {
        self.labels.set(labels);
        self.forget();
    }

    /// How many maps are kept.
    #[cfg(test)]
    pub fn kept(&self) -> usize {
        self.layouts.borrow().kept()
    }

    /// Shows the cursor on `map` from now on, the tiles of the picture
    /// drawn over the cells (`--treemap pixels`), which the arrows then
    /// move among; `None` goes back to the cell map.
    pub fn show(&self, map: Option<Rc<Map>>) {
        *self.shown.borrow_mut() = map;
    }

    /// The map the arrows move on: the picture shown, where it is of the
    /// visible root, else the cell map.
    fn moves_on(&self, ctx: &Context<'_>) -> Rc<Map> {
        match self.shown.borrow().as_ref() {
            Some(map) if map.root() == self.zoom.root() => Rc::clone(map),
            _ => self.map(ctx),
        }
    }

    /// Puts the cursor on `id`, under the map's root, the path ending
    /// there.
    #[cfg(test)]
    pub fn jump(&mut self, view: &dyn duscope_core::query::TreeView, id: u32) {
        self.path = Path::to(view, id);
    }

    /// Puts the cursor on `id`, under the map's root; false when it was
    /// there, and when `id` lies outside the map: the cursor never leaves
    /// the zoom's root ([`Cursor::inside`]).
    pub fn go_to(&mut self, view: &dyn duscope_core::query::TreeView, id: u32) -> bool {
        if self.path.cursor() == id || !self.inside(view, id) {
            return false;
        }
        self.path.jump(view, id);
        true
    }

    /// Whether `id` lies under the map's root (the zoom's), the root
    /// included: where the cursor is kept. A click, a list's row and `z`
    /// read it; the keys that walk the path keep to it by themselves.
    fn inside(&self, view: &dyn duscope_core::query::TreeView, id: u32) -> bool {
        let root = self.zoom.root();
        (root..=view.node(root).last_id).contains(&id)
    }

    /// The zoom stack and the selection, as paths relative to the view's
    /// root, to carry across a reload: the roots each `z` made and the
    /// cursors it replaced, in order, then the selection.
    #[must_use]
    pub fn paths(&self, view: &dyn duscope_core::query::TreeView) -> CursorPaths {
        let mut zooms = Vec::new();
        let stack = self.zoom.stack();
        for (i, &(_, replaced)) in stack.iter().enumerate() {
            let root = stack.get(i + 1).map_or(self.zoom.root(), |next| next.0);
            zooms.push((view.path(root), view.path(replaced)));
        }
        CursorPaths {
            zooms,
            selected: view.path(self.path.cursor()),
        }
    }

    /// Puts the cursor and the zoom where `paths` says on `view`: a zoom
    /// whose root has gone or is no longer a folder, or whose cursor has
    /// gone, ends the replay there; the selection
    /// goes to the nearest folder still there, inside the zoom's root.
    pub fn restore(&mut self, view: &dyn duscope_core::query::TreeView, paths: &CursorPaths) {
        for (root, cursor) in &paths.zooms {
            match (lookup(view, root), lookup(view, cursor)) {
                (Some(root), Some(cursor)) if view.node(root).is_dir() => {
                    self.zoom.push(root, cursor);
                }
                _ => break,
            }
        }
        let root = self.zoom.root();
        let last = view.node(root).last_id;
        let id = nearest(view, &paths.selected);
        let id = if (root..=last).contains(&id) {
            id
        } else {
            root
        };
        self.path = Path::to(view, id);
    }

    /// Does what `nav` asks; true when the cursor or the zoom changed.
    /// `viewing` sets the order of the list steps and what the mask hides.
    pub fn nav(&mut self, ctx: &Context<'_>, nav: Nav, viewing: &Viewing<'_>) -> bool {
        let view = ctx.view;
        if view.is_empty() {
            return false;
        }
        let size = ctx.opts.size;
        let cursor = self.path.cursor();
        let at_root = cursor == self.zoom.root();
        match nav {
            Nav::Move(dir) => !at_root && self.spatial(ctx, dir, viewing),
            Nav::Open => self.path.down(view, size),
            Nav::Up => {
                // At the map's root its parent is outside the map: zoom out
                // to reach it.
                if at_root && self.zoom.pop().is_none() {
                    return false;
                }
                self.path.up()
            }
            Nav::Zoom => {
                let node = view.node(cursor);
                let target = match (node.is_dir(), self.path.parent()) {
                    (true, _) => cursor,
                    (false, Some(parent)) => parent,
                    (false, None) => return false,
                };
                // The new root lies under the one it replaces.
                if target == self.zoom.root() || !self.inside(view, target) {
                    return false;
                }
                self.zoom.push(target, cursor);
                if target == cursor {
                    self.path.down(view, size);
                }
                true
            }
            Nav::Out | Nav::Reset => {
                let back = if nav == Nav::Out {
                    self.zoom.pop()
                } else {
                    self.zoom.reset()
                };
                let Some((_, cursor)) = back else {
                    return false;
                };
                self.path.jump(view, cursor);
                true
            }
            Nav::First | Nav::Last | Nav::PageUp | Nav::PageDown => {
                Step::of(nav, PAGE).is_some_and(|step| self.step(ctx, viewing, step))
            }
        }
    }

    /// Moves the cursor a `step` along its parent's children, in the order
    /// the siblings pane lists them; true when it moved. On the map's root
    /// there is no parent list to walk, and a step on goes into it instead.
    pub fn step(&mut self, ctx: &Context<'_>, viewing: &Viewing<'_>, step: Step) -> bool {
        let cursor = self.path.cursor();
        let at_root = cursor == self.zoom.root();
        let Some(parent) = self.path.parent().filter(|_| !at_root) else {
            return step == Step::Next && self.path.down(ctx.view, ctx.opts.size);
        };
        let list = viewing.children(ctx, parent);
        let at = list.iter().position(|&id| id == cursor);
        let Some(to) = step.from(at, list.len()).map(|i| list[i]) else {
            return false;
        };
        if to == cursor {
            return false;
        }
        self.path.select(to);
        true
    }

    /// The spatial move: by the beam rule among the tiles of the cursor's
    /// block the mask leaves ([`block_beam`]); true when the cursor moved.
    fn spatial(&mut self, ctx: &Context<'_>, dir: Dir, viewing: &Viewing<'_>) -> bool {
        let Some(parent) = self.path.parent() else {
            return false;
        };
        let map = self.moves_on(ctx);
        let view = ctx.view;
        let cursor = self.path.cursor();
        let mark = map.mark(view, cursor);
        let hidden = viewing.mask.map(|mask| mask.hidden_tiles(ctx, &map));
        let block = map.block(parent);
        let to = match mark {
            Mark::Tile(from) if block.contains(&from) => {
                let tiles: Vec<(usize, Rect, bool)> = block
                    .iter()
                    .map(|&i| {
                        let shown = !hidden.as_ref().is_some_and(|hidden| hidden.tile(i));
                        (i, map.tiles()[i].rect, shown)
                    })
                    .collect();
                block_beam(&tiles, from, dir)
            }
            _ => {
                let candidates = block
                    .iter()
                    .filter(|&&i| mark != Mark::Tile(i))
                    .filter(|&&i| !hidden.as_ref().is_some_and(|hidden| hidden.tile(i)))
                    .map(|&i| (i, map.tiles()[i].rect));
                beam(map.rect(mark), dir, candidates)
            }
        };
        let Some(to) = to else {
            return false;
        };
        match Self::entry_on(ctx, viewing, &map, to) {
            Some(id) if id != cursor => {
                self.path.select(id);
                true
            }
            _ => false,
        }
    }

    /// The entry a move or a click on tile `index` of `map` lands on: a
    /// tile of its own is its entry's; a pool's is the largest entry
    /// marked on it, those the mask of `viewing` hides left out. The pool's
    /// folder is listed by size as the siblings pane lists it
    /// ([`Viewing::listed`]), read once for the folder however often the
    /// cursor lands there.
    fn entry_on(ctx: &Context<'_>, viewing: &Viewing<'_>, map: &Map, index: usize) -> Option<u32> {
        let view = ctx.view;
        let tile = map.tiles()[index];
        match tile.kind {
            DrawnKind::Leaf | DrawnKind::Box { .. } | DrawnKind::Gutter => Some(tile.id),
            DrawnKind::Small | DrawnKind::Files => {
                let by_size = Viewing {
                    sort: Sort::Size,
                    ..*viewing
                };
                by_size
                    .children(ctx, tile.id)
                    .iter()
                    .copied()
                    .find(|&id| map.mark(view, id) == Mark::Tile(index))
            }
        }
    }

    /// A click at column `x`, row `y` of the map: the deepest tile drawn
    /// under the cell takes the cursor (a pool's largest entry for a
    /// pool's tile); what the mask of `viewing` hides is not drawn. With
    /// `--treemap pixels` and the picture shown, `pixel_cell` is the
    /// terminal cell's size in pixels. `None` where nothing is drawn there;
    /// otherwise whether the cursor moved.
    pub fn click(
        &mut self,
        ctx: &Context<'_>,
        viewing: &Viewing<'_>,
        x: u16,
        y: u16,
        pixel_cell: Option<(u16, u16)>,
    ) -> Option<bool> {
        let view = ctx.view;
        if view.is_empty() {
            return None;
        }
        let map = self.moves_on(ctx);
        let cell = pixel_cell.filter(|_| {
            self.shown
                .borrow()
                .as_ref()
                .is_some_and(|shown| Rc::ptr_eq(shown, &map))
        });
        let hidden = viewing.mask.map(|mask| mask.hidden_tiles(ctx, &map));
        let index = mouse::tile_at(&map, hidden.as_deref(), x, y, cell)?;
        match Self::entry_on(ctx, viewing, &map, index) {
            Some(id) if id != self.path.cursor() => {
                self.path.jump(view, id);
                Some(true)
            }
            _ => Some(false),
        }
    }

    /// Draws the map into `area` of `canvas` (the map's size from now on),
    /// without what the mask of `viewing` hides, then the link colour on
    /// the cursor's ancestors and the cursor.
    pub fn draw(
        &self,
        canvas: &mut Canvas<'_>,
        area: Area,
        ctx: &Context<'_>,
        viewing: &Viewing<'_>,
    ) {
        self.size.set((area.width, area.height));
        let map = self.map(ctx);
        for y in 0..map.cells.height().min(area.height) {
            for x in 0..map.cells.width().min(area.width) {
                if let (Some(&cell), Some(slot)) = (
                    map.cells.get(x, y),
                    canvas.cells.get_mut(area.x + x, area.y + y),
                ) {
                    *slot = cell;
                }
            }
        }
        if let Some(mask) = viewing.mask {
            mask.paint(canvas, area, ctx, &map);
        }
        viewing.freed.paint(canvas, area, &map);
        viewing.marks.paint(canvas, area, &map);
        let view = ctx.view;
        for i in self.linked(&map) {
            let (x, y, w, h) = whole_cells(map.tiles()[i].rect);
            link(canvas, area, (x, y, w, h));
        }
        if view.is_empty() {
            return;
        }
        let cursor = self.path.cursor();
        let node = view.node(cursor);
        let name = String::from_utf8_lossy(&view.name(cursor)).into_owned();
        let tag = (name, compact(node.size(ctx.opts.size)));
        mark(canvas, area, map.rect(map.mark(view, cursor)), &tag);
    }

    /// The tiles of `map` that take the link colour: the cursor's
    /// ancestors below the map's root that are boxes, outermost first.
    fn linked(&self, map: &Map) -> Vec<usize> {
        let root = self.zoom.root();
        let ancestors = self.path.ancestors();
        let below = ancestors
            .iter()
            .position(|&id| id == root)
            .map_or(ancestors.len(), |i| i + 1);
        ancestors[below..]
            .iter()
            .filter_map(|&id| map.own(id))
            .filter(|&i| matches!(map.tiles()[i].kind, DrawnKind::Box { .. }))
            .collect()
    }

    /// The cursor's marks on `map` (a picture's tiles, in pixels): the
    /// rectangle of the tile it is marked on, and those of its ancestors
    /// that take the link colour, outermost first.
    #[must_use]
    pub fn marks(&self, map: &Map, view: &dyn duscope_core::query::TreeView) -> (Rect, Vec<Rect>) {
        let links = self
            .linked(map)
            .into_iter()
            .map(|i| map.tiles()[i].rect)
            .collect();
        let cursor = if view.is_empty() {
            map.area()
        } else {
            map.rect(map.mark(view, self.path.cursor()))
        };
        (cursor, links)
    }
}

/// The cells inside `rect` (half-cell units) a box's outline is drawn on:
/// the whole rows, as the map outlines a folder.
fn whole_cells(rect: Rect) -> (u16, u16, u16, u16) {
    let top = rect.y.div_ceil(2);
    let bottom = rect.y.midpoint(rect.h);
    (rect.x, top, rect.w, bottom.saturating_sub(top))
}

/// The cells the cursor on `rect` is drawn on: the whole rows inside it
/// when there are two, else every row it touches.
fn cursor_cells(rect: Rect) -> (u16, u16, u16, u16) {
    let whole = whole_cells(rect);
    if whole.3 >= 2 {
        return whole;
    }
    let top = rect.y / 2;
    let bottom = (u32::from(rect.y) + u32::from(rect.h)).div_ceil(2);
    let rows = u16::try_from(bottom)
        .unwrap_or(u16::MAX)
        .saturating_sub(top);
    (rect.x, top, rect.w, rows)
}

/// Turns the border of the box on cells `(x, y, w, h)` of the map in
/// `area`, its title with it, to the link colour.
fn link(canvas: &mut Canvas<'_>, area: Area, (x, y, w, h): (u16, u16, u16, u16)) {
    if w == 0 || h == 0 {
        return;
    }
    let color = canvas.pack.roles.link;
    let (right, bottom) = (x + w - 1, y + h - 1);
    let edge = (x..=right)
        .flat_map(|cx| [(cx, y), (cx, bottom)])
        .chain((y..=bottom).flat_map(|cy| [(x, cy), (right, cy)]));
    for (cx, cy) in edge {
        if cx < area.width
            && cy < area.height
            && let Some(cell) = canvas.cells.get_mut(area.x + cx, area.y + cy)
        {
            cell.fg = color;
        }
    }
}

/// Outlines `rect` (half-cell units) of the map in `area` in `color`, a
/// tile under 2×2 cells filled with the colour instead; where a tile got
/// an outline, the column, row and width of its cells on the screen and
/// its right edge.
pub(crate) fn outline(
    canvas: &mut Canvas<'_>,
    area: Area,
    rect: Rect,
    color: duscope_treemap::cells::Color,
) -> Option<(u16, u16, u16, u16)> {
    let (x, y, w, h) = cursor_cells(rect);
    let (x, y) = (x.min(area.width), y.min(area.height));
    let (w, h) = (
        w.min(area.width.saturating_sub(x)),
        h.min(area.height.saturating_sub(y)),
    );
    if w == 0 || h == 0 {
        return None;
    }
    let roles = canvas.pack.roles;
    let ascii = canvas.glyphs == Glyphs::Ascii;
    let (x, y) = (area.x + x, area.y + y);
    let put = |canvas: &mut Canvas<'_>, cx: u16, cy: u16, ch: char| {
        if let Some(cell) = canvas.cells.get_mut(cx, cy) {
            *cell = duscope_treemap::cells::Cell {
                ch,
                fg: color,
                bg: roles.base,
                ..duscope_treemap::cells::Cell::default()
            };
        }
    };
    if w < 2 || h < 2 {
        let block = if ascii { '#' } else { '█' };
        for cy in y..y + h {
            for cx in x..x + w {
                put(canvas, cx, cy, block);
            }
        }
        return None;
    }
    let (hz, vt, corners) = if ascii {
        ('=', '#', ['#', '#', '#', '#'])
    } else {
        ('━', '┃', ['┏', '┓', '┗', '┛'])
    };
    let (right, bottom) = (x + w - 1, y + h - 1);
    for cx in x + 1..right {
        put(canvas, cx, y, hz);
        put(canvas, cx, bottom, hz);
    }
    for cy in y + 1..bottom {
        put(canvas, x, cy, vt);
        put(canvas, right, cy, vt);
    }
    put(canvas, x, y, corners[0]);
    put(canvas, right, y, corners[1]);
    put(canvas, x, bottom, corners[2]);
    put(canvas, right, bottom, corners[3]);
    Some((x, y, w, right))
}

/// Marks the cursor on `rect` (half-cell units) of the map in `area`: an
/// accent outline, and on a tile at least 8×2 cells the `tag` (a name and
/// a size) on its top edge; on a tile under 2×2 cells, the accent filling
/// the cells it touches.
fn mark(canvas: &mut Canvas<'_>, area: Area, rect: Rect, tag: &(String, String)) {
    let accent = canvas.pack.roles.accent;
    let Some((x, y, w, right)) = outline(canvas, area, rect, accent) else {
        return;
    };
    let roles = canvas.pack.roles;
    let ascii = canvas.glyphs == Glyphs::Ascii;
    if w < 8 {
        return;
    }
    // ` name · size ` between the corners: the name alone, then cut,
    // when the whole does not fit.
    let room = w - 4;
    let (name, size) = tag;
    let dot = if ascii { "-" } else { "·" };
    let full = format!("{name} {dot} {size}");
    let text = if canvas.width(&full) <= room {
        full
    } else {
        canvas.cut(name, room)
    };
    let label = format!(" {text} ");
    let width = canvas.width(&label);
    canvas.fill(Area::new(x + 1, y, width, 1), roles.accent);
    canvas.spans(x + 1, y, right, &[Span::bold(label, roles.crust)]);
}

#[cfg(test)]
pub(crate) mod tests;
