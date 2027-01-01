//! The legend pane: what the map's colours stand for under `--color-by`,
//! largest first, with 8-cell bars: the top seven and `… n more` for the
//! rest, or all eight where there are eight. The rows are worked out when
//! the viewer opens and when `c` or `p` change the colours. `⇥` focuses
//! it: the arrows then pick a row, and `⏎` keeps that row's tiles on the
//! map ([`crate::mask`]). A row counts files by what it stands for, its
//! [`Key`]: `⏎` filters by the key, not by the label shown. The rows of
//! every colour mode are tallied in the pass that classifies the scan
//! ([`Tally`]), without their colours, which follow from what a row stands
//! for and the pack ([`Tallies`]): `c` and `p` read no entry, but for
//! the names of `folder`'s rows, the root's tiles with bytes, which the
//! pass notes, read when that mode is first shown, and `lscolors`' for a
//! table the pass did not count with, which take a pass of their own when
//! that mode is first shown ([`keyed_rows`] reads one for any mode).

use std::cell::RefCell;
use std::cmp::Reverse;

use duscope_core::query::{Node, TreeView, children, failed};
use duscope_core::rules::Class;
use duscope_treemap::cells::Color;
use duscope_treemap::paint::{ColorBy, LsColors, PaintOpts, age_step, compact};
use ratatui_core::layout::Rect;

use super::{Context, LegendRow, Ranks};
use crate::layout::inner;
use crate::widgets::{Canvas, ListRow, border};

/// The legend rows shown whole; with more, one fewer and `… n more`.
const LEGEND_ROWS: usize = 8;
/// Under `--color-by folder --pool-files`, the label of the row of the
/// root's files: a name no folder can have, since a name holds no `/`, and
/// short enough for the focused pane's 8 columns of name.
pub const POOLED_LABEL: &str = "files ./";
/// The bar of a legend row.
const LEGEND_BAR: u16 = 8;

/// The legend pane in `pane`, border included: `rows`, largest first,
/// under `title`; with `selected` (the pane focused) the accent border and
/// a `▸` marker on that row.
pub fn legend(
    canvas: &mut Canvas<'_>,
    pane: Rect,
    title: &str,
    rows: &[LegendRow],
    total: u64,
    selected: Option<usize>,
) {
    let roles = canvas.pack.roles;
    let focused = selected.is_some();
    let frame = if focused {
        roles.accent
    } else {
        border(canvas.pack, false)
    };
    canvas.pane(pane, title, frame);
    let area = inner(pane);
    let room = usize::from(area.height);
    let shown = shown_rows(rows.len(), room);
    // The focused pane gives up two columns of name to its marker.
    let name_width = if focused { 8 } else { 10 };
    let draw = |canvas: &mut Canvas<'_>, row: usize, label: &str, bytes: u64, color: Color| {
        let y = area.y + u16::try_from(row).unwrap_or(u16::MAX);
        let size = compact(bytes);
        canvas.list_row(
            area.x,
            y,
            area.right(),
            &ListRow {
                current: focused.then_some(selected == Some(row)),
                color,
                name: label,
                name_color: None,
                size: &size,
                share: Context::share(bytes, total),
            },
            name_width,
            LEGEND_BAR,
        );
    };
    for (row, entry) in rows.iter().take(shown).enumerate() {
        draw(canvas, row, &entry.label, entry.bytes, entry.color);
    }
    if shown < rows.len() {
        let bytes = rows[shown..].iter().map(|r| r.bytes).sum();
        let label = format!("… {} more", rows.len() - shown);
        draw(canvas, shown, &label, bytes, roles.overlay1);
    }
}

/// How many of `count` legend rows are listed in `room` rows, before a
/// `… n more` row for the rest: all when they fit.
#[must_use]
pub fn shown_rows(count: usize, room: usize) -> usize {
    if count <= LEGEND_ROWS.min(room) {
        count
    } else {
        LEGEND_ROWS.min(room).saturating_sub(1)
    }
}

/// [`keyed_rows`] without the keys.
#[cfg(test)]
pub fn legend_rows(ctx: &Context<'_>) -> (&'static str, Vec<LegendRow>) {
    let (title, rows) = keyed_rows(ctx);
    (title, rows.into_iter().map(|(_, row)| row).collect())
}

/// The legend's title and rows for the colours `opts` paints with,
/// largest first, each with the key it stands for: the classes' bytes for
/// `type`; the files' `LS_COLORS` colours (the class colour where it gives
/// none) for `lscolors`; the root's tiles' bytes for `folder`; the bytes at
/// each depth for `level` and at each age for `age`, a file below the
/// `--depth` cap counted with the folder the map draws whole. One pass over
/// the scan, but for `folder`: the rows read alone, which the viewer's
/// [`Tallies`] give without one.
#[cfg(test)]
pub fn keyed_rows(ctx: &Context<'_>) -> (&'static str, Vec<(Key, LegendRow)>) {
    let tallies = match &ctx.opts.color_by {
        // The root's tiles, which the tallies read when they are asked.
        ColorBy::Folder => Tallies::default(),
        _ => read_all(ctx, Tally::new(ctx.view, ctx.opts)).tallies(),
    };
    tallies.keyed(ctx)
}

/// `tally` fed every entry of the scan, in id order, each file with its
/// class.
fn read_all<'t>(ctx: &Context<'_>, mut tally: Tally<'t>) -> Tally<'t> {
    let view = ctx.view;
    for id in 0..view.len() {
        let node = view.node(id);
        // A folder's own class is not counted: the tally reads folders
        // only to know which a file is in.
        let class = if node.is_dir() {
            Class::Other
        } else {
            ctx.class(&node)
        };
        tally.add(&node, class);
    }
    tally
}

/// The legend's title for the colours `opts` paints with.
#[must_use]
pub fn legend_title(opts: &PaintOpts<'_>) -> &'static str {
    match &opts.color_by {
        ColorBy::Type => "by type",
        ColorBy::LsColors(_) => "by LS_COLORS",
        ColorBy::Folder => "by top folder",
        ColorBy::Level => "by depth",
        ColorBy::Age => "by age",
    }
}

/// The legend's rows of every colour mode but `folder`, tallied as the
/// scan's entries are read in id order, each with its class: the bytes of
/// each row, in the order rows first appear, as [`keyed_rows`] counts them.
/// The viewer feeds it from the pass that classifies the scan, so that its
/// legend reads nothing more, whatever mode and pack it shows ([`Tallies`]).
/// `lscolors`' rows are counted for the table `opts` paints with where it
/// gives a colour ([`Tally::lscolors`] counts them alone, for another): a
/// table that gives none colours as `type` does. `folder`'s rows are the
/// root's tiles: it notes the root's children with bytes, for them.
pub struct Tally<'t> {
    view: &'t dyn TreeView,
    opts: &'t PaintOpts<'t>,
    /// The folders above the entry read last, the root first: where the
    /// `--depth` cap cuts a file's path, read without a lookup.
    open: Vec<Node>,
    /// Whether it counts `type`'s, `level`'s and `age`'s rows: all but a
    /// pass for `lscolors` alone.
    all: bool,
    by_type: Counts,
    level: Counts,
    age: Counts,
    /// `lscolors`' rows, with the table they are counted for and its
    /// suffixes by their last letter.
    ls: Option<(&'t LsColors, Suffixes, Counts)>,
    /// The root's children with bytes, for `folder`'s rows.
    top: Vec<Top>,
}

/// A child of the root with bytes, as the pass reads it: its id, its bytes
/// and whether it is a folder.
type Top = (u32, u64, bool);

impl std::fmt::Debug for Tally<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tally")
            .field("rows", &self.by_type.rows.len())
            .finish_non_exhaustive()
    }
}

impl<'t> Tally<'t> {
    /// An empty tally of every colour mode's rows but `folder`'s, for
    /// `view` painted with `opts`: `lscolors`' for the table `opts` paints
    /// with, when it does and the table gives a colour.
    #[must_use]
    pub fn new(view: &'t dyn TreeView, opts: &'t PaintOpts<'t>) -> Tally<'t> {
        let ls = match &opts.color_by {
            ColorBy::LsColors(table) if *table != LsColors::default() => {
                Some((table, Suffixes::of(table), Counts::default()))
            }
            _ => None,
        };
        Tally {
            view,
            opts,
            open: Vec::new(),
            all: true,
            by_type: Counts::default(),
            level: Counts::default(),
            age: Counts::default(),
            ls,
            top: Vec::new(),
        }
    }

    /// An empty tally of `lscolors`' rows alone, for `table`.
    #[must_use]
    pub fn lscolors(
        view: &'t dyn TreeView,
        opts: &'t PaintOpts<'t>,
        table: &'t LsColors,
    ) -> Tally<'t> {
        Tally {
            all: false,
            ls: Some((table, Suffixes::of(table), Counts::default())),
            ..Tally::new(view, opts)
        }
    }

    /// Counts the next entry, `class` its class; the entries come in id
    /// order, folders included.
    pub fn add(&mut self, node: &Node, class: Class) {
        while self.open.last().is_some_and(|dir| dir.last_id < node.id) {
            self.open.pop();
        }
        if self.all && node.depth == 1 {
            let bytes = node.counted(self.opts.size);
            if bytes > 0 {
                self.top.push((node.id, bytes, node.is_dir()));
            }
        }
        if node.is_dir() {
            self.open.push(*node);
            return;
        }
        let bytes = node.counted(self.opts.size);
        let class_slot = class_slot(class);
        if self.all {
            self.by_type.add(class_slot, || Key::Class(class), bytes);
            let shown = self.shown(node);
            let depth = shown.depth;
            self.level.add(depth as usize, || Key::Depth(depth), bytes);
            let step = age_step(self.opts.now, shown.max_mtime_ns);
            self.age.add(step, || Key::Age(step), bytes);
        }
        if let Some((table, suffixes, counts)) = &mut self.ls {
            // The slots: `ex`, then each suffix, then each class.
            match suffixes.key(table, &self.view.name(node.id), node.mode) {
                Some(Key::Suffix(at)) => counts.add(1 + at, || Key::Suffix(at), bytes),
                Some(key) => counts.add(0, || key, bytes),
                None => counts.add(
                    1 + table.suffixes.len() + class_slot,
                    || Key::Class(class),
                    bytes,
                ),
            }
        }
    }

    /// The rows counted, each mode's, for the legend to show.
    #[must_use]
    pub fn tallies(self) -> Tallies {
        Tallies {
            by_type: self.by_type.rows,
            level: self.level.rows,
            age: self.age.rows,
            lscolors: RefCell::new(
                self.ls
                    .map(|(table, _, counts)| (table.clone(), counts.rows)),
            ),
            folder: RefCell::new(None),
            top: Some(self.top),
        }
    }

    /// The entry whose tile holds file `node`: the file, or below the
    /// `--depth` cap the folder at the cap, drawn whole.
    fn shown(&self, node: &Node) -> Node {
        match self.opts.depth.map(|d| d.max(1)) {
            Some(cap) if node.depth > cap => self
                .open
                .iter()
                .find(|dir| dir.depth == cap)
                .copied()
                .unwrap_or_else(|| climb(self.view, cap, node)),
            _ => *node,
        }
    }
}

/// A colour mode's rows as counted, without their colours: each row's key
/// and bytes, in the order rows first appear.
type Rows = Vec<(Key, u64)>;

/// One colour mode's rows as a [`Tally`] counts them: each row's key and
/// bytes, in the order rows first appear, found by a slot of the key's
/// (its class's place, its depth, its age step, its suffix's place).
#[derive(Debug, Default)]
struct Counts {
    /// Each slot's row in `rows`, where it has one.
    at: Vec<Option<usize>>,
    rows: Rows,
}

/// The slots [`Counts`] finds rows by; a key of a slot past them (a depth
/// no tree reaches, a suffix of a table longer than any terminal's) is
/// found among the rows.
const SLOTS: usize = 1 << 10;

impl Counts {
    /// Adds `bytes` to the row of slot `slot`, a new one of `key` the
    /// first time.
    fn add(&mut self, slot: usize, key: impl FnOnce() -> Key, bytes: u64) {
        if slot >= SLOTS {
            let key = key();
            match self.rows.iter_mut().find(|row| row.0 == key) {
                Some(row) => row.1 = row.1.saturating_add(bytes),
                None => self.rows.push((key, bytes)),
            }
            return;
        }
        if slot >= self.at.len() {
            self.at.resize(slot + 1, None);
        }
        if let Some(i) = self.at[slot] {
            self.rows[i].1 = self.rows[i].1.saturating_add(bytes);
        } else {
            self.at[slot] = Some(self.rows.len());
            self.rows.push((key(), bytes));
        }
    }
}

/// `class`'s place among the classes.
fn class_slot(class: Class) -> usize {
    Class::ALL.iter().position(|&c| c == class).unwrap_or(0)
}

/// Every colour mode's legend rows, as the pass that classifies the scan
/// tallied them ([`Tally`]), without their colours: a row's colour is the
/// pack's for what it stands for (a class, a depth, an age, a place among
/// the root's tiles), or `LS_COLORS`' for its entry, so `c` and `p` give
/// the legend without reading an entry. `folder`'s rows, the root's tiles
/// with bytes as the pass noted them, take their names, read when that
/// mode is first shown, and are kept; `lscolors`' rows for a table the
/// pass did not count with (`LS_COLORS`, given after the viewer opens) are
/// a pass of their own when that mode is first shown, kept for that table.
#[derive(Debug, Default)]
pub struct Tallies {
    by_type: Rows,
    level: Rows,
    age: Rows,
    /// `lscolors`' rows, with the table they were counted for.
    lscolors: RefCell<Option<(LsColors, Rows)>>,
    /// `folder`'s rows, the root's tiles with bytes, each with its place.
    folder: RefCell<Option<Vec<(usize, Key, u64)>>>,
    /// The root's children with bytes, as the pass noted them; without
    /// one, `folder`'s rows read the root's children.
    top: Option<Vec<Top>>,
}

impl Tallies {
    /// The legend's title and rows for the colours `ctx.opts` paints with,
    /// largest first, each with the key it stands for: [`keyed_rows`]'s.
    /// After a failed read of the saved scan, none: every entry of it reads
    /// as empty from then on, and the rows tallied before are not shown.
    pub fn keyed(&self, ctx: &Context<'_>) -> (&'static str, Vec<(Key, LegendRow)>) {
        let opts = ctx.opts;
        if failed(ctx.view) {
            return (legend_title(opts), Vec::new());
        }
        let pack = opts.pack;
        let colored = |rows: &[(Key, u64)]| -> Vec<(Key, LegendRow)> {
            rows.iter()
                .map(|(key, bytes)| {
                    let color = match key {
                        Key::Class(class) => pack.class(*class),
                        Key::Depth(depth) => pack.cycle[*depth as usize % pack.cycle.len()],
                        Key::Age(step) => pack.age[*step],
                        Key::Executable | Key::Suffix(_) => ls_color(opts, key),
                        Key::Top(_) | Key::Pooled => pack.roles.text,
                    };
                    row(opts, key, *bytes, color)
                })
                .collect()
        };
        let rows = match &opts.color_by {
            ColorBy::Type => colored(&self.by_type),
            ColorBy::Level => colored(&self.level),
            ColorBy::Age => colored(&self.age),
            // A table that gives no colour colours as `type`.
            ColorBy::LsColors(table) if *table == LsColors::default() => colored(&self.by_type),
            ColorBy::LsColors(table) => colored(&self.lscolors(ctx, table)),
            ColorBy::Folder => {
                let mut folder = self.folder.borrow_mut();
                folder
                    .get_or_insert_with(|| folder_rows(ctx, self.top.as_deref()))
                    .iter()
                    .map(|(rank, key, bytes)| {
                        row(opts, key, *bytes, pack.cycle[rank % pack.cycle.len()])
                    })
                    .collect()
            }
        };
        (legend_title(opts), largest_first(rows))
    }

    /// `lscolors`' rows for `table`: those counted, or a pass over the scan
    /// for another table, kept.
    fn lscolors(&self, ctx: &Context<'_>, table: &LsColors) -> Rows {
        if let Some((counted, rows)) = &*self.lscolors.borrow()
            && counted == table
        {
            return rows.clone();
        }
        let tally = read_all(ctx, Tally::lscolors(ctx.view, ctx.opts, table));
        let rows = tally
            .ls
            .map(|(_, _, counts)| counts.rows)
            .unwrap_or_default();
        *self.lscolors.borrow_mut() = Some((table.clone(), rows.clone()));
        rows
    }
}

/// The legend row of `key` and `bytes` in `color`, labelled as `opts`
/// paints.
fn row(opts: &PaintOpts<'_>, key: &Key, bytes: u64, color: Color) -> (Key, LegendRow) {
    (
        key.clone(),
        LegendRow {
            label: key.label(opts),
            bytes,
            color,
        },
    )
}

/// `LS_COLORS`' colour of the row of `key` (`ex`, a suffix), in the table
/// `opts` paints with.
fn ls_color(opts: &PaintOpts<'_>, key: &Key) -> Color {
    let table = match &opts.color_by {
        ColorBy::LsColors(table) => Some(table),
        _ => None,
    };
    let color = match key {
        Key::Executable => table.and_then(|t| t.executable),
        Key::Suffix(at) => table
            .and_then(|t| t.suffixes.get(*at))
            .map(|&(_, color)| color),
        _ => None,
    };
    color.unwrap_or(opts.pack.roles.text)
}

/// `rows` with bytes, largest first; equal sizes keep their order.
fn largest_first(rows: Vec<(Key, LegendRow)>) -> Vec<(Key, LegendRow)> {
    let mut rows: Vec<(Key, LegendRow)> = rows.into_iter().filter(|r| r.1.bytes > 0).collect();
    rows.sort_by_key(|row| Reverse(row.1.bytes));
    rows
}

/// What a legend row stands for, which `⏎` on it filters by: a reload
/// keeps it, as it keeps a name where a rank may move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// A class (`type`, and `lscolors` where `LS_COLORS` gives no colour).
    Class(Class),
    /// `LS_COLORS`'s colour for an executable.
    Executable,
    /// `LS_COLORS`'s suffix at this place in its table.
    Suffix(usize),
    /// A depth (`level`).
    Depth(u32),
    /// An age step (`age`).
    Age(usize),
    /// A tile of the root's (`folder`): the entry of this name, as bytes.
    Top(Vec<u8>),
    /// The root's files pooled under `--pool-files` (`folder`).
    Pooled,
}

impl Key {
    /// The row's label, under the colours `opts` paints with.
    fn label(&self, opts: &PaintOpts<'_>) -> String {
        const AGES: [&str; 5] = ["< 1 day", "< 1 week", "< 1 month", "< 1 year", "older"];
        match self {
            Key::Class(class) => class.as_str().to_owned(),
            Key::Executable => "executable".to_owned(),
            Key::Suffix(at) => match &opts.color_by {
                ColorBy::LsColors(table) => table
                    .suffixes
                    .get(*at)
                    .map_or_else(String::new, |(suffix, _)| format!("*{suffix}")),
                _ => String::new(),
            },
            Key::Depth(depth) => format!("depth {depth}"),
            Key::Age(step) => AGES[*step].to_owned(),
            Key::Top(name) => String::from_utf8_lossy(name).into_owned(),
            Key::Pooled => POOLED_LABEL.to_owned(),
        }
    }

    /// Whether file `node` counts under this key's row, by the colours
    /// `ctx.opts` paints with; read without building a key or a label for
    /// it. A folder counts under none.
    #[must_use]
    pub fn holds(&self, ctx: &Context<'_>, node: &Node) -> bool {
        if node.is_dir() {
            return false;
        }
        match self {
            Key::Top(name) => {
                top_tile(ctx, node).is_some_and(|top| *ctx.view.name(top.id) == **name)
            }
            Key::Pooled => top_tile(ctx, node).is_none(),
            _ => entry(
                ctx.view,
                ctx.opts,
                node,
                || ctx.class(node),
                || shown(ctx, node),
            )
            .is_some_and(|(key, _)| key == *self),
        }
    }
}

/// The legend row file `node` counts under, by the colours `opts` paints
/// `view` with, given its `class` and the entry whose tile holds it
/// (`shown`): the row's key and colour. `None` under `--color-by folder`,
/// whose rows are the root's tiles ([`Key::Top`], [`Key::Pooled`]).
fn entry(
    view: &dyn TreeView,
    opts: &PaintOpts<'_>,
    node: &Node,
    class: impl FnOnce() -> Class,
    shown: impl FnOnce() -> Node,
) -> Option<(Key, Color)> {
    let pack = opts.pack;
    Some(match &opts.color_by {
        ColorBy::Type => {
            let class = class();
            (Key::Class(class), pack.class(class))
        }
        ColorBy::LsColors(table) => {
            if let Some((key, color)) = ls_key(table, &view.name(node.id), node.mode) {
                (key, color)
            } else {
                let class = class();
                (Key::Class(class), pack.class(class))
            }
        }
        ColorBy::Level => {
            let depth = shown().depth;
            (
                Key::Depth(depth),
                pack.cycle[depth as usize % pack.cycle.len()],
            )
        }
        ColorBy::Age => {
            let step = age_step(opts.now, shown().max_mtime_ns);
            (Key::Age(step), pack.age[step])
        }
        ColorBy::Folder => return None,
    })
}

/// The ancestor of `node` at depth `cap` (or the first one at or above
/// it), read up its path.
fn climb(view: &dyn TreeView, cap: u32, node: &Node) -> Node {
    let mut at = *node;
    while at.depth > cap {
        at = view.node(at.parent);
    }
    at
}

/// The entry whose tile holds file `node` under the `--depth` cap of
/// `ctx.opts`: the file, or the folder at the cap, drawn whole.
fn shown(ctx: &Context<'_>, node: &Node) -> Node {
    match ctx.opts.depth.map(|d| d.max(1)) {
        Some(cap) => climb(ctx.view, cap, node),
        None => *node,
    }
}

/// The root's tile `node` is in under `--color-by folder`: its top-level
/// entry, where that has a tile of its own; `None` for the root's files
/// pooled under `--pool-files` (and for the root).
fn top_tile(ctx: &Context<'_>, node: &Node) -> Option<Node> {
    let view = ctx.view;
    let mut top = *node;
    while top.depth > 1 {
        top = view.node(top.parent);
    }
    (top.depth == 1 && ctx.ranks.by_id.contains_key(&top.id)).then_some(top)
}

/// The key of the legend row file `node` counts under, by the colours
/// `ctx.opts` paints with: under `--color-by folder` its top-level entry's
/// name, or [`Key::Pooled`] for the root's files pooled under
/// `--pool-files`.
#[cfg(test)]
#[must_use]
pub fn legend_key(ctx: &Context<'_>, node: &Node) -> Key {
    if let Some((key, _)) = entry(
        ctx.view,
        ctx.opts,
        node,
        || ctx.class(node),
        || shown(ctx, node),
    ) {
        return key;
    }
    match top_tile(ctx, node) {
        Some(top) => Key::Top(ctx.view.name(top.id).into_owned()),
        None => Key::Pooled,
    }
}

/// The label of the legend row file `node` counts under ([`legend_key`]'s).
#[cfg(test)]
#[must_use]
pub fn legend_label(ctx: &Context<'_>, node: &Node) -> String {
    legend_key(ctx, node).label(ctx.opts)
}

/// The legend's rows under `--color-by folder`: the root's tiles with
/// bytes in the order the map lays them out, each with its place, whose
/// colour of the cycle it takes, the root's files pooled under
/// `--pool-files` as one more. From `top`, the root's children with bytes
/// as the pass noted them, reading only the tiles' names; without it, from
/// the root's children read.
fn folder_rows(ctx: &Context<'_>, top: Option<&[Top]>) -> Vec<(usize, Key, u64)> {
    let view = ctx.view;
    let mut ranked: Vec<(usize, Key, u64)> = Vec::new();
    let mut pooled = 0u64;
    let mut tile = |(id, bytes, is_dir): Top| {
        // The legend shows no row without bytes.
        if bytes == 0 {
            return;
        }
        if let Some(&rank) = ctx.ranks.by_id.get(&id) {
            ranked.push((rank, Key::Top(view.name(id).to_vec()), bytes));
        } else if !is_dir {
            pooled = pooled.saturating_add(bytes);
        }
    };
    if let Some(top) = top {
        top.iter().copied().for_each(&mut tile);
    } else {
        let root = view.node(0);
        if root.is_dir() {
            for id in children(view, &root) {
                let node = view.node(id);
                tile((id, node.counted(ctx.opts.size), node.is_dir()));
            }
        }
    }
    if let Some(rank) = ctx.ranks.files {
        ranked.push((rank, Key::Pooled, pooled));
    }
    ranked.sort_by_key(|&(rank, ..)| rank);
    ranked
}

/// The `LS_COLORS` entry that colours a file named `name` with `mode`, as
/// [`LsColors::of`] picks it: `ex` for an executable, else the last suffix
/// the name ends with, its letters lowered; with its colour. Nothing is
/// allocated: a mask asks it of each file.
fn ls_key(table: &LsColors, name: &[u8], mode: Option<u32>) -> Option<(Key, Color)> {
    if let Some(color) = table.executable
        && mode.is_some_and(|m| m & 0o111 != 0)
    {
        return Some((Key::Executable, color));
    }
    table
        .suffixes
        .iter()
        .rposition(|(suffix, _)| ends_with(name, suffix.as_bytes()))
        .map(|at| (Key::Suffix(at), table.suffixes[at].1))
}

/// Whether `name`, its letters lowered, ends with `suffix`.
fn ends_with(name: &[u8], suffix: &[u8]) -> bool {
    name.len() >= suffix.len()
        && name[name.len() - suffix.len()..]
            .iter()
            .zip(suffix)
            .all(|(n, s)| n.to_ascii_lowercase() == *s)
}

/// An `LS_COLORS` table's suffixes by their last letter, for the pass that
/// counts a file under the entry [`ls_key`] finds for it without trying
/// each of the table's hundreds of suffixes: a name ends only with those
/// that end as it does, its last letter lowered, and with an empty one.
#[derive(Debug)]
pub(crate) struct Suffixes {
    /// The places in the table of the suffixes ending with each byte, in
    /// the table's order.
    by_last: Vec<Vec<usize>>,
    /// The last place of an empty suffix, which every name ends with.
    empty: Option<usize>,
}

impl Suffixes {
    /// `table`'s suffixes by their last letter.
    pub(crate) fn of(table: &LsColors) -> Suffixes {
        let mut by_last = vec![Vec::new(); 256];
        let mut empty = None;
        for (at, (suffix, _)) in table.suffixes.iter().enumerate() {
            match suffix.as_bytes().last() {
                Some(&last) => by_last[usize::from(last)].push(at),
                None => empty = Some(at),
            }
        }
        Suffixes { by_last, empty }
    }

    /// The key [`ls_key`] gives a file named `name` with `mode` in `table`,
    /// the table these are the suffixes of.
    pub(crate) fn key(&self, table: &LsColors, name: &[u8], mode: Option<u32>) -> Option<Key> {
        if table.executable.is_some() && mode.is_some_and(|m| m & 0o111 != 0) {
            return Some(Key::Executable);
        }
        // The last suffix of the table the name ends with: the last of
        // those ending as it does, or an empty one after it.
        let ending = name.last().map_or(&[][..], |&last| {
            self.by_last[usize::from(last.to_ascii_lowercase())].as_slice()
        });
        let found = ending
            .iter()
            .rev()
            .copied()
            .find(|&at| ends_with(name, table.suffixes[at].0.as_bytes()));
        found.max(self.empty).map(Key::Suffix)
    }
}

/// The places of the root's tiles as the map lays them out: its children,
/// under `--pool-files` its folders and one tile for its files, by the size
/// the map weighs them by, largest first, equals in their order.
pub fn ranks(view: &dyn TreeView, opts: &PaintOpts<'_>) -> Ranks {
    let root = view.node(0);
    if view.is_empty() || !root.is_dir() {
        return Ranks::default();
    }
    let mut items: Vec<(u64, Option<u32>)> = Vec::new();
    let (mut pooled, mut any) = (0u64, false);
    for id in children(view, &root) {
        let node = view.node(id);
        if opts.pool_files && !node.is_dir() {
            pooled = pooled.saturating_add(node.counted(opts.size));
            any = true;
        } else {
            items.push((node.counted(opts.size), Some(id)));
        }
    }
    if any {
        items.push((pooled, None));
    }
    items.sort_by_key(|&(bytes, _)| Reverse(bytes));
    let mut ranks = Ranks::default();
    for (rank, &(_, id)) in items.iter().enumerate() {
        match id {
            Some(id) => {
                ranks.by_id.insert(id, rank);
            }
            None => ranks.files = Some(rank),
        }
    }
    ranks
}
