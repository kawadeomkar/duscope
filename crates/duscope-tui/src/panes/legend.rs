//! The legend pane: what the map's colours stand for under `--color-by`,
//! largest first, with 8-cell bars: the top seven and `… n more` for the
//! rest, or all eight where there are eight. The rows are worked out when
//! the viewer opens and when `c` or `p` change the colours. `⇥` focuses
//! it: the arrows then pick a row, and `⏎` keeps that row's tiles on the
//! map ([`crate::mask`]). A row counts files by what it stands for, its
//! [`Key`]: `⏎` filters by the key, not by the label shown. The viewer's
//! first rows are tallied in the pass that classifies the scan ([`Tally`]),
//! the rows of a colour mode or pack chosen later in a pass of their own
//! ([`keyed_rows`]).

use std::cmp::Reverse;

use duscope_core::query::{Node, TreeView, children};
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
/// the scan, but for `folder`.
pub fn keyed_rows(ctx: &Context<'_>) -> (&'static str, Vec<(Key, LegendRow)>) {
    let title = legend_title(ctx.opts);
    if matches!(ctx.opts.color_by, ColorBy::Folder) {
        return (title, largest_first(folder_rows(ctx)));
    }
    let view = ctx.view;
    let mut tally = Tally::new(view, ctx.opts);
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
    (title, tally.keyed())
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

/// The legend's rows, tallied as the scan's entries are read in id order,
/// each with its class: the bytes of each row, in the order rows first
/// appear, as [`keyed_rows`] counts them. The viewer feeds it from the
/// pass that classifies the scan, so that its first legend reads nothing
/// more. Under `--color-by folder` it counts nothing: those rows are the
/// root's tiles ([`keyed_rows`]).
pub struct Tally<'t> {
    view: &'t dyn TreeView,
    opts: &'t PaintOpts<'t>,
    /// The folders above the entry read last, the root first: where the
    /// `--depth` cap cuts a file's path, read without a lookup.
    open: Vec<Node>,
    /// Each row's key, bytes and colour, in the order rows first appear.
    rows: Vec<(Key, u64, Color)>,
}

impl std::fmt::Debug for Tally<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tally")
            .field("rows", &self.rows.len())
            .finish_non_exhaustive()
    }
}

impl<'t> Tally<'t> {
    /// An empty tally for the colours `opts` paints `view` with.
    #[must_use]
    pub fn new(view: &'t dyn TreeView, opts: &'t PaintOpts<'t>) -> Tally<'t> {
        Tally {
            view,
            opts,
            open: Vec::new(),
            rows: Vec::new(),
        }
    }

    /// Counts the next entry, `class` its class; the entries come in id
    /// order, folders included.
    pub fn add(&mut self, node: &Node, class: Class) {
        while self.open.last().is_some_and(|dir| dir.last_id < node.id) {
            self.open.pop();
        }
        if node.is_dir() {
            self.open.push(*node);
            return;
        }
        let Some((key, color)) = entry(self.view, self.opts, node, || class, || self.shown(node))
        else {
            return;
        };
        let bytes = node.counted(self.opts.size);
        if let Some(row) = self.rows.iter_mut().find(|row| row.0 == key) {
            row.1 += bytes;
        } else {
            self.rows.push((key, bytes, color));
        }
    }

    /// The rows counted, largest first, those of no bytes left out, each
    /// with the key it stands for.
    #[must_use]
    pub fn keyed(self) -> Vec<(Key, LegendRow)> {
        let opts = self.opts;
        largest_first(
            self.rows
                .into_iter()
                .map(|(key, bytes, color)| {
                    let label = key.label(opts);
                    (
                        key,
                        LegendRow {
                            label,
                            bytes,
                            color,
                        },
                    )
                })
                .collect(),
        )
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

/// The legend's rows under `--color-by folder`: the root's tiles in the
/// order the map lays them out, each in its colour of the cycle, the
/// root's files pooled under `--pool-files` as one more.
fn folder_rows(ctx: &Context<'_>) -> Vec<(Key, LegendRow)> {
    let (pack, view, size) = (ctx.opts.pack, ctx.view, ctx.opts.size);
    let root = view.node(0);
    let mut ranked: Vec<(usize, Key, LegendRow)> = Vec::new();
    let mut pooled = 0u64;
    if root.is_dir() {
        for id in children(view, &root) {
            let node = view.node(id);
            if let Some(&rank) = ctx.ranks.by_id.get(&id) {
                let name = view.name(id);
                ranked.push((
                    rank,
                    Key::Top(name.to_vec()),
                    LegendRow {
                        label: String::from_utf8_lossy(&name).into_owned(),
                        bytes: node.counted(size),
                        color: pack.cycle[rank % pack.cycle.len()],
                    },
                ));
            } else if !node.is_dir() {
                pooled = pooled.saturating_add(node.counted(size));
            }
        }
    }
    if let Some(rank) = ctx.ranks.files {
        ranked.push((
            rank,
            Key::Pooled,
            LegendRow {
                label: POOLED_LABEL.to_owned(),
                bytes: pooled,
                color: pack.cycle[rank % pack.cycle.len()],
            },
        ));
    }
    ranked.sort_by_key(|&(rank, ..)| rank);
    ranked.into_iter().map(|(_, key, row)| (key, row)).collect()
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
    let ends_with = |suffix: &[u8]| {
        name.len() >= suffix.len()
            && name[name.len() - suffix.len()..]
                .iter()
                .zip(suffix)
                .all(|(n, s)| n.to_ascii_lowercase() == *s)
    };
    table
        .suffixes
        .iter()
        .rposition(|(suffix, _)| ends_with(suffix.as_bytes()))
        .map(|at| (Key::Suffix(at), table.suffixes[at].1))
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
