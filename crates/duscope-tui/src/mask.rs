//! The mask: what `/` (a glob) or `⏎` on a legend or types row leaves on
//! the map, the rest not painted, without a new layout, as
//! `GrandPerspective`'s mask draws it.
//!
//! A glob is matched as `--glob` matches, against the path relative to the
//! scan's root (`*.zip` at any depth, `/Library/*` from the root): a tile
//! shows when its entry's path or a folder above it matches. A folder too
//! small to open, a pool (`+N small`) and the files' tile show when
//! something drawn in them would.
//!
//! What shows is worked out once for each mask, the first time it is asked,
//! in one pass over the scan in id order ([`Verdicts`]): each entry is read
//! once, a glob's path built from the folders open above it with one match
//! for the entry, and each folder, as the pass leaves it, marked with
//! whether a file under it is kept and how many of its child folders show.
//! After it a list (the siblings pane, the list view) costs its rows, a map
//! its tiles and, for a pool, its folder's drawn children, whatever lies
//! below them; repainting costs a pass over the cells.
//!
//! The boxes and gutters of open folders are structure, drawn whatever the
//! mask leaves; what the mask hides takes the base colour, half a cell at a
//! time where the half blocks allow it.

use std::cell::{OnceCell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use duscope_core::query::{Filters, Node, globs, ids};
use duscope_core::rules::Class;
use duscope_treemap::Rect;
use duscope_treemap::cells::Cell;
use duscope_treemap::paint::{DrawnKind, Glyphs};
use ratatui_core::layout::Rect as Area;

use crate::panes::{Context, LegendKey};
use crate::widgets::Canvas;
use crate::zoom::Map;

/// The entries the largest files under a mask are ranked from
/// ([`crate::views::largest`]).
pub(crate) const WALK_BUDGET: usize = 256 * 1024;
/// The maps whose hidden tiles are kept.
const KEPT: usize = 32;
/// A map's cell marked hidden in its top half, and in its bottom half.
pub(crate) const TOP: u8 = 1;
pub(crate) const BOTTOM: u8 = 2;

/// What decides an entry.
#[derive(Debug, Clone)]
enum Rule {
    /// `/`: its path, or a folder above it, matches the glob.
    Glob(Box<Filters>),
    /// `⏎` on a legend row: it counts under that row, by what the row
    /// stands for.
    Legend(LegendKey),
    /// `⏎` on a types row: a file of that class.
    Class(Class),
}

/// A mask on the map, and what it hides on each map painted.
#[derive(Debug)]
pub struct Mask {
    rule: Rule,
    /// What shows, worked out the first time the mask is asked.
    verdicts: OnceCell<Verdicts>,
    hidden: RefCell<HashMap<(u32, u16, u16), Rc<Hidden>>>,
}

/// What a mask decides of every entry of the scan, from one pass over its
/// ids in order: a bit for each entry, and two numbers for each folder.
#[derive(Debug, Default)]
struct Verdicts {
    /// By id, a bit each: whether the entry shows, which a folder does when
    /// the rule keeps it or a file under it.
    shows: Vec<u64>,
    /// The folders, in id order, and beside each how many of its child
    /// folders show: what a pool of folders is told by.
    folders: Vec<u32>,
    shown_dirs: Vec<u32>,
    /// The ids the pass read, `0..read`: all of them, unless a saved
    /// scan's read failed part way. An entry past it shows, as one whose
    /// folders were not all read.
    read: u32,
}

impl Verdicts {
    /// Whether entry `id` shows.
    fn shows(&self, id: u32) -> bool {
        id >= self.read
            || self
                .shows
                .get((id / 64) as usize)
                .is_some_and(|bits| bits >> (id % 64) & 1 == 1)
    }

    /// How many of the ids `first..=last`, all read, show.
    fn count(&self, first: u32, last: u32) -> u64 {
        if first > last {
            return 0;
        }
        let (start, end) = ((first / 64) as usize, (last / 64) as usize);
        let low = !0u64 << (first % 64);
        let high = !0u64 >> (63 - last % 64);
        let word = |at: usize| self.shows.get(at).copied().unwrap_or(0);
        if start == end {
            return u64::from((word(start) & low & high).count_ones());
        }
        let inner: u64 = (start + 1..end)
            .map(|at| u64::from(word(at).count_ones()))
            .sum();
        u64::from((word(start) & low).count_ones())
            + inner
            + u64::from((word(end) & high).count_ones())
    }

    /// How many of folder `dir`'s child folders show.
    fn dirs_shown(&self, dir: u32) -> u64 {
        self.folders
            .binary_search(&dir)
            .ok()
            .and_then(|at| self.shown_dirs.get(at))
            .map_or(0, |&n| u64::from(n))
    }

    fn mark(&mut self, id: u32) {
        if let Some(bits) = self.shows.get_mut((id / 64) as usize) {
            *bits |= 1 << (id % 64);
        }
    }
}

/// A folder the pass is inside: what it knows of it so far.
struct Open {
    id: u32,
    /// The last id of its subtree.
    last: u32,
    /// Its path's length in the pass's path.
    path: usize,
    /// A glob's: whether its path or a folder above it matches.
    matched: bool,
    /// Whether the rule keeps it by itself.
    kept: bool,
    /// Whether a file under it is kept.
    holds: bool,
    /// Its place in [`Verdicts::folders`].
    at: usize,
}

/// Which of a folder's children a pool's tile holds, those with no tile
/// of their own.
#[derive(Debug, Clone, Copy)]
enum Pool {
    /// The `N files` tile under `--pool-files`: the files.
    Files,
    /// A `+N small` tile: the children.
    Small,
    /// A `+N small` tile beside a drawn `N files` tile: the folders.
    Folders,
}

/// What a mask hides on one map.
#[derive(Debug)]
pub struct Hidden {
    /// By tile index: whether the mask hides it.
    tiles: Vec<bool>,
    /// By cell: [`TOP`] and [`BOTTOM`] for the halves hidden.
    cells: Vec<u8>,
    width: u16,
    height: u16,
}

impl Hidden {
    /// Whether the mask hides the tile at this index of [`Map::tiles`].
    #[must_use]
    pub fn tile(&self, index: usize) -> bool {
        self.tiles.get(index).copied().unwrap_or(false)
    }
}

impl Mask {
    /// The mask of `pattern`, a glob as `--glob` takes it; the error says
    /// why it is not one.
    pub fn glob(pattern: &str) -> Result<Mask, String> {
        let set = globs([pattern])?;
        // `Filters` matches the path and the folders above it for
        // `--exclude`: what a tile needs here, read as "keeps".
        let filters = Filters {
            exclude: Some(set),
            ..Filters::default()
        };
        Ok(Mask::new(Rule::Glob(Box::new(filters))))
    }

    /// The mask of the legend row that stands for `key`.
    #[must_use]
    pub fn legend(key: LegendKey) -> Mask {
        Mask::new(Rule::Legend(key))
    }

    /// The mask of `class`.
    #[must_use]
    pub fn class(class: Class) -> Mask {
        Mask::new(Rule::Class(class))
    }

    /// Whether the mask is a glob `/` typed.
    #[must_use]
    pub fn is_glob(&self) -> bool {
        matches!(self.rule, Rule::Glob(_))
    }

    /// Whether the mask reads the legend's rows.
    #[must_use]
    pub fn is_legend(&self) -> bool {
        matches!(self.rule, Rule::Legend(_))
    }

    /// The same mask, forgetting what it has hidden so far: a reload's ids
    /// are new.
    #[must_use]
    pub fn fresh(&self) -> Mask {
        Mask::new(self.rule.clone())
    }

    fn new(rule: Rule) -> Mask {
        Mask {
            rule,
            verdicts: OnceCell::new(),
            hidden: RefCell::new(HashMap::new()),
        }
    }

    /// Whether the rule keeps `node`, read by itself.
    #[must_use]
    pub fn keeps(&self, ctx: &Context<'_>, node: &Node) -> bool {
        match &self.rule {
            Rule::Glob(filters) => filters.excludes(ctx.view, node),
            Rule::Legend(key) => key.holds(ctx, node),
            Rule::Class(class) => {
                !node.is_dir()
                    && ctx
                        .class_of
                        .get(node.id as usize)
                        .is_some_and(|c| c == class)
            }
        }
    }

    /// Whether `node`, a row of a list, shows: the rule keeps it, or it is
    /// a folder that holds a file the rule keeps.
    #[must_use]
    pub fn shows(&self, ctx: &Context<'_>, node: &Node) -> bool {
        self.verdicts(ctx).shows(node.id)
    }

    /// What shows, worked out by the first call.
    fn verdicts(&self, ctx: &Context<'_>) -> &Verdicts {
        self.verdicts.get_or_init(|| self.pass(ctx))
    }

    /// The pass over the scan, in id order: each entry read once and
    /// decided by itself, each folder decided as the pass leaves it. A
    /// glob's path is the path of the folder open above the entry and its
    /// name, matched once: whether a folder above it matches is that
    /// folder's own answer, as `--exclude` matches the path and each folder
    /// above it.
    fn pass(&self, ctx: &Context<'_>) -> Verdicts {
        let view = ctx.view;
        let mut out = Verdicts {
            shows: vec![0; view.len().div_ceil(64) as usize],
            ..Verdicts::default()
        };
        if view.is_empty() {
            return out;
        }
        let root = view.node(0);
        let glob = match &self.rule {
            Rule::Glob(filters) => filters.exclude.as_ref(),
            Rule::Legend(_) | Rule::Class(_) => None,
        };
        let mut open: Vec<Open> = Vec::new();
        let mut path: Vec<u8> = Vec::new();
        for id in ids(view, 0, root.last_id) {
            while open.last().is_some_and(|dir| id > dir.last) {
                leave(&mut open, &mut out, false);
            }
            let node = if id == 0 { root } else { view.node(id) };
            let kept = match glob {
                // The root's path is empty, and above none.
                Some(set) if id != 0 => {
                    let at = open.last().map_or(0, |dir| dir.path);
                    path.truncate(at);
                    if at > 0 {
                        path.push(b'/');
                    }
                    path.extend_from_slice(&view.name(id));
                    open.last().is_some_and(|dir| dir.matched) || set.is_match(&path)
                }
                _ => self.keeps(ctx, &node),
            };
            out.read = id.saturating_add(1);
            if node.is_dir() {
                out.folders.push(id);
                out.shown_dirs.push(0);
                open.push(Open {
                    id,
                    last: node.last_id,
                    path: path.len(),
                    matched: glob.is_some() && id != 0 && kept,
                    kept,
                    holds: false,
                    at: out.folders.len() - 1,
                });
            } else if kept {
                out.mark(id);
                if let Some(dir) = open.last_mut() {
                    dir.holds = true;
                }
            }
        }
        // A read that failed part way leaves the folders open undecided:
        // they show.
        let cut = out.read < view.len();
        while !open.is_empty() {
            leave(&mut open, &mut out, cut);
        }
        out
    }

    /// Whether a pool of `dir` shows: one of the members of `pool`, its
    /// children with no tile of their own on `map`, shows. Told by counts:
    /// those of `dir`'s files and child folders that show, less those of
    /// them drawn on tiles of their own in its block.
    fn pool_shows(&self, ctx: &Context<'_>, map: &Map, dir: u32, pool: Pool) -> bool {
        let verdicts = self.verdicts(ctx);
        let node = ctx.view.node(dir);
        if node.last_id >= verdicts.read {
            return true;
        }
        let files = match pool {
            Pool::Files | Pool::Small => dir
                .checked_add(1)
                .map_or(0, |first| verdicts.count(first, node.files_end)),
            Pool::Folders => 0,
        };
        let dirs = match pool {
            Pool::Folders | Pool::Small => verdicts.dirs_shown(dir),
            Pool::Files => 0,
        };
        let (mut own_files, mut own_dirs) = (0u64, 0u64);
        for &i in map.block(dir) {
            let tile = &map.tiles()[i];
            let own = matches!(
                tile.kind,
                DrawnKind::Leaf | DrawnKind::Box { .. } | DrawnKind::Gutter
            );
            if own && tile.id != dir && verdicts.shows(tile.id) {
                if tile.id <= node.files_end {
                    own_files += 1;
                } else {
                    own_dirs += 1;
                }
            }
        }
        files > own_files || dirs > own_dirs
    }

    /// What the mask hides on `map`, worked out once.
    fn hidden(&self, ctx: &Context<'_>, map: &Map) -> Rc<Hidden> {
        let (w, h) = (map.cells.width(), map.cells.height());
        let key = (map.root(), w, h);
        if let Some(found) = self.hidden.borrow().get(&key) {
            return Rc::clone(found);
        }
        let verdicts = self.verdicts(ctx);
        let tiles: Vec<bool> = map
            .tiles()
            .iter()
            .map(|tile| match tile.kind {
                DrawnKind::Leaf | DrawnKind::Box { open: false } => !verdicts.shows(tile.id),
                DrawnKind::Small => {
                    // Under `--pool-files` the folder's files are in its
                    // files' tile where that is drawn, not in this pool.
                    let files_drawn = map
                        .block(tile.id)
                        .iter()
                        .any(|&i| map.tiles()[i].kind == DrawnKind::Files);
                    let pool = if files_drawn {
                        Pool::Folders
                    } else {
                        Pool::Small
                    };
                    !self.pool_shows(ctx, map, tile.id, pool)
                }
                DrawnKind::Files => !self.pool_shows(ctx, map, tile.id, Pool::Files),
                DrawnKind::Box { open: true } | DrawnKind::Gutter => false,
            })
            .collect();
        let mut cells = vec![0u8; usize::from(w) * usize::from(h)];
        for (tile, _) in map
            .tiles()
            .iter()
            .zip(&tiles)
            .filter(|&(_, &hidden)| hidden)
        {
            // A box at the `--depth` cap keeps its outline and title.
            let rect = if matches!(tile.kind, DrawnKind::Box { .. }) {
                inset(tile.rect)
            } else {
                tile.rect
            };
            mark(&mut cells, rect, w, h);
        }
        let hidden = Rc::new(Hidden {
            tiles,
            cells,
            width: w,
            height: h,
        });
        let mut kept = self.hidden.borrow_mut();
        if kept.len() >= KEPT {
            kept.clear();
        }
        kept.insert(key, Rc::clone(&hidden));
        hidden
    }

    /// Hides what the mask hides on `map`, drawn into `area` of `canvas`.
    pub fn paint(&self, canvas: &mut Canvas<'_>, area: Area, ctx: &Context<'_>, map: &Map) {
        let hidden = self.hidden(ctx, map);
        let base = canvas.pack.roles.base;
        let halves = canvas.glyphs == Glyphs::Unicode && !canvas.pack.shades;
        for y in 0..hidden.height.min(area.height) {
            for x in 0..hidden.width.min(area.width) {
                let index = usize::from(y) * usize::from(hidden.width) + usize::from(x);
                let flags = hidden.cells[index];
                if flags == 0 {
                    continue;
                }
                let Some(cell) = canvas.cells.get_mut(area.x + x, area.y + y) else {
                    continue;
                };
                *cell = masked(*cell, flags, base, halves);
            }
        }
    }

    /// What the mask hides on `map`.
    #[must_use]
    pub fn hidden_tiles(&self, ctx: &Context<'_>, map: &Map) -> Rc<Hidden> {
        self.hidden(ctx, map)
    }
}

/// Leaves the folder the pass is deepest in: it shows when the rule keeps
/// it or a file under it is kept, or, `cut` short, as one undecided; its
/// parent learns both.
fn leave(open: &mut Vec<Open>, out: &mut Verdicts, cut: bool) {
    let Some(dir) = open.pop() else {
        return;
    };
    let holds = dir.holds || cut;
    let shows = dir.kept || holds;
    if shows {
        out.mark(dir.id);
    }
    if let Some(parent) = open.last_mut() {
        parent.holds |= holds;
        if shows && let Some(n) = out.shown_dirs.get_mut(parent.at) {
            *n = n.saturating_add(1);
        }
    }
}

/// `rect` less its one-cell inset (a column at each side, a row, two
/// units, at each end).
fn inset(rect: Rect) -> Rect {
    Rect::new(
        rect.x + 1,
        rect.y + 2,
        rect.w.saturating_sub(2),
        rect.h.saturating_sub(4),
    )
}

/// Marks the cells of `rect` (half-cell units) hidden.
pub(crate) fn mark(cells: &mut [u8], rect: Rect, w: u16, h: u16) {
    let right = rect.x.saturating_add(rect.w).min(w);
    let bottom = u32::from(rect.y) + u32::from(rect.h);
    let units = u32::from(h) * 2;
    for y in u32::from(rect.y)..bottom.min(units) {
        let half = if y % 2 == 0 { TOP } else { BOTTOM };
        let row = usize::try_from(y / 2).unwrap_or(usize::MAX);
        for x in rect.x..right {
            cells[row * usize::from(w) + usize::from(x)] |= half;
        }
    }
}

/// `cell`, with the halves `flags` names not painted: the base colour in
/// their place; a cell with both halves hidden is blank, and where the
/// map's cells cannot be split in halves (`halves` false) a half keeps the
/// cell.
pub(crate) fn masked(
    cell: Cell,
    flags: u8,
    base: duscope_treemap::cells::Color,
    halves: bool,
) -> Cell {
    if flags == TOP | BOTTOM {
        return Cell {
            ch: ' ',
            bg: base,
            ..Cell::default()
        };
    }
    if !halves {
        return cell;
    }
    let half_block = cell.ch == '▀';
    let (fg, bg) = if half_block {
        (cell.fg, cell.bg)
    } else {
        (cell.bg, cell.bg)
    };
    let (fg, bg) = if flags == TOP { (base, bg) } else { (fg, base) };
    Cell {
        ch: '▀',
        fg,
        bg,
        ..Cell::default()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::fmt::Write as _;
    use std::path::PathBuf;

    use duscope_core::arena::Arena;
    use duscope_core::interchange::import::{ImportFormat, import};
    use duscope_core::query::ArenaView;
    use duscope_core::rollup::{RollUp, roll_up};
    use duscope_treemap::packs::Pack;
    use duscope_treemap::paint::{ColorBy, DrawnKind, PaintOpts};

    use duscope_core::query::{Node, TreeView};
    use duscope_core::rules::Class;
    use proptest::prelude::*;

    use super::{Mask, Pool};
    use crate::panes::tests::{classes, opts};
    use crate::panes::{Context, LegendKey, ranks};
    use crate::zoom::Map;

    /// A root of two large folders, two files and forty small folders of
    /// one small file each: under `--pool-files` the files one tile, the
    /// small folders a `+N small` tile.
    fn pooled_beside_files() -> (Arena, RollUp) {
        let (mib, kib) = (1u64 << 20, 1u64 << 10);
        let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/scan"}"#);
        let file =
            |name: &str, size: u64| format!(r#"{{"name":"{name}","asize":{size},"dsize":{size}}}"#);
        for (name, size) in [("f1.txt", 10 * mib), ("f2.log", 5 * mib)] {
            let _ = write!(json, ",{}", file(name, size));
        }
        for (dir, name, size) in [("big1", "a.bin", 50 * mib), ("big2", "b.bin", 30 * mib)] {
            let _ = write!(json, r#",[{{"name":"{dir}"}},{}]"#, file(name, size));
        }
        for i in 0..40 {
            let _ = write!(
                json,
                r#",[{{"name":"t{i:02}"}},{}]"#,
                file("x.bin", 4 * kib)
            );
        }
        json.push_str("]]");
        let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
            .unwrap()
            .arena;
        let rollup = roll_up(&mut arena);
        (arena, rollup)
    }

    #[test]
    fn p5_tui_02_a_small_pool_beside_the_files_tile_shows_only_for_its_own_members() {
        let tree = pooled_beside_files();
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/scan"));
        let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
        let paint = PaintOpts {
            pool_files: true,
            ..opts(&mocha, &classes, ColorBy::Type)
        };
        let class_of = duscope_treemap::paint::classes_of(&view, &classes);
        let ranks = ranks(&view, &paint);
        let dominant = RefCell::default();
        let ctx = Context {
            view: &view,
            opts: &paint,
            class_of: &class_of,
            dominant: &dominant,
            ranks: &ranks,
            root: "/scan",
            root_parent: "/",
        };
        let map = Map::paint(&ctx, 0, 80, 20, false);
        let tile = |kind| {
            map.block(0)
                .iter()
                .copied()
                .find(|&i| map.tiles()[i].kind == kind)
                .unwrap_or_else(|| panic!("no {kind:?} tile in {:?}", map.tiles()))
        };
        let (small, files) = (tile(DrawnKind::Small), tile(DrawnKind::Files));
        // A glob that matches one of the root's files: the files' tile
        // shows, and the pool, which holds none of them, is hidden.
        let hidden = Mask::glob("*.log").unwrap().hidden_tiles(&ctx, &map);
        assert!(!hidden.tile(files));
        assert!(hidden.tile(small), "the pool holds no file of the root's");
        // One that matches a file in a small folder: the pool shows, the
        // files' tile does not.
        let hidden = Mask::glob("t07/*").unwrap().hidden_tiles(&ctx, &map);
        assert!(!hidden.tile(small));
        assert!(hidden.tile(files));
        // Without `--pool-files` the root's files are tiles of their own or
        // in the pool: a file the pool holds lights it.
        let unpooled = opts(&mocha, &classes, ColorBy::Type);
        let ranks = crate::panes::ranks(&view, &unpooled);
        let ctx = Context {
            opts: &unpooled,
            ranks: &ranks,
            ..ctx
        };
        let map = Map::paint(&ctx, 0, 80, 20, false);
        assert!(
            !map.block(0)
                .iter()
                .any(|&i| map.tiles()[i].kind == DrawnKind::Files)
        );
        let hidden = Mask::glob("*.log").unwrap().hidden_tiles(&ctx, &map);
        let lit = map
            .block(0)
            .iter()
            .copied()
            .filter(|&i| !hidden.tile(i))
            .count();
        assert!(lit > 0, "f2.log's tile, or the pool it is in");
    }

    const NAMES: [&str; 10] = [
        "a", "b", "ab", "lib", "src", "x.zip", "a.zip", "y.txt", "z.jpg", "c.rs",
    ];
    const GLOBS: [&str; 12] = [
        "*.zip",
        "a*",
        "/a*",
        "a/*",
        "*/b",
        "lib/**",
        "**/src/*.rs",
        "x.zip",
        "/lib",
        "*a*",
        "a?",
        "*.zzz",
    ];

    /// A tree from `items`, each one closing up to `up` of the folders
    /// open, then opening a folder or adding a file of `2^(size % 24)`
    /// bytes, named from [`NAMES`] (a digit before the extension where
    /// the folder has the name already).
    fn tree_of(items: &[(u8, bool, usize, u32)]) -> (Arena, RollUp) {
        let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/t"}"#);
        let mut open: Vec<HashSet<String>> = vec![HashSet::new()];
        for &(up, dir, name, size) in items {
            for _ in 0..usize::from(up).min(open.len() - 1) {
                json.push(']');
                open.pop();
            }
            let given = NAMES[name % NAMES.len()];
            let (stem, ext) = given.split_at(given.find('.').unwrap_or(given.len()));
            let names = open.last_mut().unwrap();
            let name = (0..=names.len())
                .map(|k| {
                    if k == 0 {
                        given.to_owned()
                    } else {
                        format!("{stem}{k}{ext}")
                    }
                })
                .find(|name| !names.contains(name))
                .unwrap();
            names.insert(name.clone());
            if dir {
                let _ = write!(json, r#",[{{"name":"{name}"}}"#);
                open.push(HashSet::new());
            } else {
                let size = 1u64 << (size % 24);
                let _ = write!(
                    json,
                    r#",{{"name":"{name}","asize":{size},"dsize":{size}}}"#
                );
            }
        }
        json.push_str(&"]".repeat(open.len() - 1));
        json.push_str("]]");
        let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
            .unwrap()
            .arena;
        let rollup = roll_up(&mut arena);
        (arena, rollup)
    }

    /// Whether `node` shows, read entry by entry with no bound: the rule
    /// keeps it, or a file under it.
    fn walked_shows(mask: &Mask, ctx: &Context<'_>, node: &Node) -> bool {
        mask.keeps(ctx, node)
            || (node.is_dir()
                && (node.id + 1..=node.last_id).any(|id| {
                    let below = ctx.view.node(id);
                    !below.is_dir() && mask.keeps(ctx, &below)
                }))
    }

    /// Whether a pool of `dir` shows, its members walked child by child
    /// with no bound, those with a tile of their own on `map` left out.
    fn walked_pool(mask: &Mask, ctx: &Context<'_>, map: &Map, dir: u32, pool: Pool) -> bool {
        let node = ctx.view.node(dir);
        let (first, last) = match pool {
            Pool::Files => (dir + 1, node.files_end),
            Pool::Small => (dir + 1, node.last_id),
            Pool::Folders => (node.files_end + 1, node.last_id),
        };
        let mut next = first;
        while next <= last {
            let child = ctx.view.node(next);
            next = child.last_id + 1;
            if map.own(child.id).is_none() && walked_shows(mask, ctx, &child) {
                return true;
            }
        }
        false
    }

    /// What `mask` hides of tile `index` of `map`, its members walked.
    fn walked_hides(mask: &Mask, ctx: &Context<'_>, map: &Map, index: usize) -> bool {
        let tile = &map.tiles()[index];
        match tile.kind {
            DrawnKind::Leaf | DrawnKind::Box { open: false } => {
                !walked_shows(mask, ctx, &ctx.view.node(tile.id))
            }
            DrawnKind::Small => {
                let files_drawn = map
                    .block(tile.id)
                    .iter()
                    .any(|&i| map.tiles()[i].kind == DrawnKind::Files);
                let pool = if files_drawn {
                    Pool::Folders
                } else {
                    Pool::Small
                };
                !walked_pool(mask, ctx, map, tile.id, pool)
            }
            DrawnKind::Files => !walked_pool(mask, ctx, map, tile.id, Pool::Files),
            DrawnKind::Box { open: true } | DrawnKind::Gutter => false,
        }
    }

    fn mask_of(rule: u8, at: usize) -> Mask {
        const CLASSES: [Class; 4] = [Class::Archives, Class::Media, Class::Code, Class::Other];
        match rule % 3 {
            0 => Mask::glob(GLOBS[at % GLOBS.len()]).unwrap(),
            1 => Mask::class(CLASSES[at % CLASSES.len()]),
            _ => Mask::legend(match at % 5 {
                0 => LegendKey::Class(CLASSES[at % CLASSES.len()]),
                1 => LegendKey::Depth(u32::try_from(at % 4).unwrap()),
                2 => LegendKey::Age(at % 5),
                3 => LegendKey::Top(NAMES[at % NAMES.len()].as_bytes().to_vec()),
                _ => LegendKey::Pooled,
            }),
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// What the mask's one pass decides, of every entry, of every tile
        /// of maps of the root and of a folder, with and without
        /// `--pool-files`, is what reading each one's entries with no
        /// bound decides.
        #[test]
        fn p5_tui_03_the_pass_decides_what_an_unbounded_walk_decides(
            items in proptest::collection::vec((0u8..3, any::<bool>(), 0usize..10, any::<u32>()), 1..80),
            rule in 0u8..3,
            at in 0usize..60,
            color in 0usize..4,
            pool_files in any::<bool>(),
            size in (8u16..60, 3u16..20),
            zoom in any::<prop::sample::Index>(),
        ) {
            let tree = tree_of(&items);
            let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/t"));
            let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
            let color_by = [ColorBy::Type, ColorBy::Folder, ColorBy::Level, ColorBy::Age][color].clone();
            let paint = PaintOpts {
                pool_files,
                ..opts(&mocha, &classes, color_by)
            };
            let class_of = duscope_treemap::paint::classes_of(&view, &classes);
            let ranks = ranks(&view, &paint);
            let dominant = RefCell::default();
            let ctx = Context {
                view: &view,
                opts: &paint,
                class_of: &class_of,
                dominant: &dominant,
                ranks: &ranks,
                root: "/t",
                root_parent: "/",
            };
            let mask = mask_of(rule, at);
            for id in 0..view.len() {
                let node = view.node(id);
                prop_assert_eq!(mask.shows(&ctx, &node), walked_shows(&mask, &ctx, &node), "entry {}", id);
            }
            let folders: Vec<u32> = (0..view.len()).filter(|&id| view.node(id).is_dir()).collect();
            let folder = folders[zoom.index(folders.len())];
            for root in [0, folder] {
                let map = Map::paint(&ctx, root, size.0, size.1, false);
                let hidden = mask.hidden_tiles(&ctx, &map);
                for index in 0..map.tiles().len() {
                    prop_assert_eq!(
                        hidden.tile(index),
                        walked_hides(&mask, &ctx, &map, index),
                        "tile {:?} of the map of {}", map.tiles()[index], root
                    );
                }
            }
        }
    }
}
