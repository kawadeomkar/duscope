//! The static treemap: a scan painted into a [`CellBuffer`] by the drawing
//! rules of the proposal's design system.
//!
//! The map is laid out in half-cell units (a column wide, half a row tall),
//! squarified level by level until a tile is smaller than `--min-tile`
//! units, as `GrandPerspective` nests to file depth. Each directory's tile
//! is, by size:
//!
//! - a depth-1 folder of at least 6×3 cells: an outlined box titled
//!   `name · size` on its top border, its children inside a one-cell inset;
//! - a deeper folder of at least 7×4 cells: an outlined box without a title;
//! - at least 3×2 cells: a gutter group, a one-unit strip along its top and
//!   a one-column strip along its left in the crust colour, its children in
//!   the rest;
//! - smaller: a leaf in the colour of the class holding most of its bytes.
//!
//! At the `--depth` cap a folder does not open: a box keeps its outline
//! (and at depth 1 its title, so `--depth 1` draws the proposal's mockup),
//! filled as a leaf; anything smaller is a leaf.
//!
//! Border colours step overlay1, surface2, surface1 by depth. Leaves fill
//! their tile with their colour, every second sibling mixed 20% toward the
//! base. A leaf of at least 5 columns is labelled `  name `, and one of at
//! least 8×2 cells gets a second row `  size `, in crust on a light fill
//! (luminance above 0.18) and in text otherwise; where crust is not the
//! darker of the two (the light pack), in whichever of the pack's text,
//! crust and base colours reads best, and black or white on the 16 ANSI
//! colours. What rounds below
//! `--min-tile` is pooled into the parent's `+N small` tile. With the
//! `no-color` pack tiles are `░▒▓█` shades by depth and labels carry the
//! class letter. Names are measured and cut in terminal columns, with
//! control characters shown as escapes (`\x1b`); a file whose
//! bytes are charged elsewhere (a later hard link, a clone) weighs nothing.
//!
//! The viewer's map ([`paint_unlabelled`]) carries no labels below the
//! depth-1 titles: its panes name whatever the cursor is on. Painted with
//! [`paint_viewer`], it also names the tiles it drew ([`Drawn`]), which
//! the viewer's cursor moves between; [`paint_viewer_labelled`] is the same
//! map with `t`'s labels on tiles of at least 8×2 cells.
//!
//! By type, a folder drawn as one tile, and the `--pool-files` tile of a
//! folder's files, take the colour of the class holding most of the bytes
//! under it ([`dominant`]), a walk of its subtree for each. The viewer works
//! every folder's out once, in the pass that classifies the scan
//! ([`classify_scan`]), and paints with them ([`paint_viewer_worked`]). By
//! folder, level or age the files tile takes the colour one of its files
//! would: its top-level folder's, its depth's, the newest file's age.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use duscope_core::query::{Node, SizeKind, TreeView, children, classify, failed, ids};
use duscope_core::rules::{Class, Classes};

use crate::cells::{Cell, CellBuffer, Color, lay_out};
use crate::packs::Pack;
use crate::width::{columns, pieces};
use crate::{Algorithm, Rect, layout};

/// How far, in percent, every second sibling's fill is mixed toward the
/// pack's base.
pub(crate) const TINT: u8 = 20;

/// What colours the tiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ColorBy {
    /// The file class (the default).
    Type,
    /// The top-level folder, through the pack's cycle.
    Folder,
    /// The depth, through the pack's cycle.
    Level,
    /// The newest modification time, through the pack's age ramp.
    Age,
    /// `LS_COLORS`' colours for files, the class colour where it has none
    /// and for folders.
    LsColors(LsColors),
}

/// What `--color-by lscolors` takes from `LS_COLORS`: the colour of
/// executable files (`ex=`) and of names ending in a suffix (`*suffix=`,
/// `*.tar.gz=` among them). Folders, and the other keys, keep the pack's
/// colours.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LsColors {
    /// `ex=`: a file with an execute bit, when the scan collected modes.
    pub executable: Option<Color>,
    /// `*suffix=`, lower-cased, in the order given: as in GNU `ls`, the
    /// last one that matches wins, and case does not matter.
    pub suffixes: Vec<(String, Color)>,
}

impl LsColors {
    /// The colour `ls` gives a file named `name` with `mode`: `ex=` for an
    /// executable (which `ls` checks before the suffixes), else the last
    /// suffix the name ends with.
    #[must_use]
    pub fn of(&self, name: &[u8], mode: Option<u32>) -> Option<Color> {
        if let Some(color) = self.executable
            && mode.is_some_and(|m| m & 0o111 != 0)
        {
            return Some(color);
        }
        let name = name.to_ascii_lowercase();
        self.suffixes
            .iter()
            .rev()
            .find(|(suffix, _)| name.ends_with(suffix.as_bytes()))
            .map(|&(_, color)| color)
    }
}

/// The characters a map is drawn with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Glyphs {
    /// Box drawing, half blocks and `░▒▓█`.
    Unicode,
    /// `+-|`, whole cells and `#=-+` shades, for terminals without UTF-8.
    Ascii,
}

/// How a map is painted.
#[derive(Debug, Clone)]
pub struct PaintOpts<'a> {
    /// The colours.
    pub pack: &'a Pack,
    /// What colours the tiles.
    pub color_by: ColorBy,
    /// The characters.
    pub glyphs: Glyphs,
    /// `--depth`: folders at this depth do not open. One large enough for
    /// a box keeps its outline (and at depth 1 its title), filled as a
    /// leaf in place of its children; a smaller one is a leaf. 0 counts as
    /// 1, as `top --depth 0` lists depth 1.
    pub depth: Option<u32>,
    /// `--min-tile`: the smallest tile side drawn, in units.
    pub min_tile: u16,
    /// `--pool-files`: each directory's files make one tile.
    pub pool_files: bool,
    /// The size tiles are weighed by.
    pub size: SizeKind,
    /// Now, for `--color-by age`.
    pub now: i64,
    /// The classes table.
    pub classes: &'a Classes,
}

/// One half-cell unit of the map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Unit {
    color: Color,
    /// The depth that painted it, for the `no-color` shades.
    depth: u8,
}

/// The painter's state: the units, the overlay of border and label cells,
/// and each entry's class.
struct Painter<'v, 'o, 'c, V: TreeView + ?Sized> {
    view: &'v V,
    opts: &'o PaintOpts<'o>,
    w: u16,
    h_units: u16,
    units: Vec<Unit>,
    overlay: Vec<Option<Cell>>,
    /// Each entry's class, by pre-order id.
    class_of: Cow<'c, [Class]>,
    /// The folders' dominant classes the viewer worked out, where it did.
    known: Option<&'c dyn Fn(u32) -> Option<Dominant>>,
    /// Which tiles are labelled; the depth-1 titles are drawn either way.
    labels: Labels,
    /// The tiles drawn, when the viewer asks for them.
    drawn: Option<Vec<Drawn>>,
    /// The depth in the scan of the map's root, below the scan's root when
    /// the viewer zooms: added to a tile's depth for its `level` colour.
    depth_base: u32,
    /// What the viewer keeps of the maps it painted: read before the scan,
    /// and filled with what is read.
    kept: Option<KeptAt<'c>>,
}

/// Which tiles of a map are labelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Labels {
    /// None: the viewer's map, whose panes name its tiles.
    None,
    /// The static map's: a name from 5 columns, a size row from 8×2 cells.
    Static,
    /// The viewer's with `t`: tiles of at least 8×2 cells.
    Tiles,
}

/// A tile of the viewer's map, as [`paint_viewer`] drew it, or as the
/// map in pixels laid it out ([`crate::pixels::Picture`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Drawn {
    /// The entry it shows; for [`DrawnKind::Small`] and
    /// [`DrawnKind::Files`], the folder whose children it pools.
    pub id: u32,
    /// The folder whose block holds it.
    pub parent: u32,
    /// Where: in half-cell units on the cell map, in pixels on the
    /// picture.
    pub rect: Rect,
    /// How it is drawn.
    pub kind: DrawnKind,
}

/// How a [`Drawn`] tile is drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawnKind {
    /// One tile: a file, or a folder too small to open.
    Leaf,
    /// An outlined folder, its children inside when `open` (not at the
    /// `--depth` cap). The picture draws no outline: its folders whose
    /// children are laid out inside them are open boxes.
    Box {
        /// Whether its children are drawn.
        open: bool,
    },
    /// A gutter group, its children inside.
    Gutter,
    /// The folder's `+N small` tile: its children too small to draw.
    Small,
    /// Under `--pool-files`, the folder's files as one tile.
    Files,
}

/// Where a zoomed viewer's map stands in the scan, so that its tiles keep
/// the colours the whole map gives them, in cells and in pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Base {
    /// The depth in the scan of the map's root: 0 for the scan's root.
    pub depth: u32,
    /// Below the scan's root, the `--color-by folder` place of the
    /// top-level folder the map is inside.
    pub folder: Option<usize>,
}

/// A folder's dominant classes, as [`dominant`] answers for it: the class
/// holding most of the bytes of the files under it, and of its own files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dominant {
    /// Of every file under the folder.
    pub tree: Class,
    /// Of the folder's own files (its ids up to `files_end`).
    pub own: Class,
}

/// Each entry's class and each folder's dominant classes, worked out in
/// one pass over the scan ([`classify_scan`]).
#[derive(Debug, Clone, Default)]
pub struct Classified {
    /// Each entry's class by pre-order id, as [`classes_of`] gives it.
    pub class_of: Vec<Class>,
    /// Each folder's dominant classes, by id.
    pub dominant: HashMap<u32, Dominant>,
}

/// What the viewer has worked out for its maps: each entry's class, and
/// the dominant classes of the folders it knows them for, by the painted
/// view's ids; `None` from `dominant` has the painter walk the folder.
#[derive(Clone, Copy)]
pub struct Worked<'c> {
    /// Each entry's class, by id.
    pub class_of: &'c [Class],
    /// A folder's dominant classes, where they are known.
    pub dominant: &'c dyn Fn(u32) -> Option<Dominant>,
}

impl std::fmt::Debug for Worked<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Worked")
            .field("class_of", &self.class_of.len())
            .finish_non_exhaustive()
    }
}

/// Paints the scan in `view` as a map of `w` columns and `h` rows, at most
/// 32767 (twice that in half-cell units).
#[must_use]
pub fn paint(view: &(impl TreeView + ?Sized), opts: &PaintOpts<'_>, w: u16, h: u16) -> CellBuffer {
    let h = h.min(u16::MAX / 2);
    let mut buffer = CellBuffer::new(w, h);
    paint_into(
        view,
        opts,
        h,
        &mut buffer,
        Painted::of(None, None, Labels::Static),
    );
    buffer
}

/// Paints the scan as [`paint`] does, without labels on its tiles: the
/// viewer's map, whose panes carry each tile's name and size. Folders keep
/// their outlines and the depth-1 boxes their titles. `class_of` is
/// [`classes_of`]'s answer for `view` and `opts.classes`, which the viewer
/// works out once rather than for every frame.
#[must_use]
pub fn paint_unlabelled(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    w: u16,
    h: u16,
    class_of: &[Class],
) -> CellBuffer {
    let h = h.min(u16::MAX / 2);
    let mut buffer = CellBuffer::new(w, h);
    paint_into(
        view,
        opts,
        h,
        &mut buffer,
        Painted::of(Some(unknown(class_of)), None, Labels::None),
    );
    buffer
}

/// Paints the viewer's map as [`paint_unlabelled`] does, and names the
/// tiles drawn. `view` is the map's root as a scan of its own (the
/// subtree the viewer zooms to), `class_of` its entries' classes, and
/// `base` where that root stands in the scan: a zoomed map is drawn as the
/// map of its root, its children the titled boxes, in the colours the
/// whole map gives its tiles.
#[must_use]
pub fn paint_viewer(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    w: u16,
    h: u16,
    class_of: &[Class],
    base: Base,
) -> (CellBuffer, Vec<Drawn>) {
    let h = h.min(u16::MAX / 2);
    let mut buffer = CellBuffer::new(w, h);
    let drawn = paint_into(
        view,
        opts,
        h,
        &mut buffer,
        Painted::of(Some(unknown(class_of)), Some(base), Labels::None),
    );
    (buffer, drawn)
}

/// Paints the viewer's map as [`paint_viewer`] does, with the labels `t`
/// turns on: a name and a size on tiles of at least 8×2 cells.
#[must_use]
pub fn paint_viewer_labelled(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    w: u16,
    h: u16,
    class_of: &[Class],
    base: Base,
) -> (CellBuffer, Vec<Drawn>) {
    let h = h.min(u16::MAX / 2);
    let mut buffer = CellBuffer::new(w, h);
    let drawn = paint_into(
        view,
        opts,
        h,
        &mut buffer,
        Painted::of(Some(unknown(class_of)), Some(base), Labels::Tiles),
    );
    (buffer, drawn)
}

/// Paints the viewer's map as [`paint_viewer`] does, with `t`'s labels
/// when `labelled` ([`paint_viewer_labelled`]), each folder's dominant
/// classes read from `worked` where it knows them rather than walked.
#[must_use]
pub fn paint_viewer_worked(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    w: u16,
    h: u16,
    worked: Worked<'_>,
    base: Base,
    labelled: bool,
) -> (CellBuffer, Vec<Drawn>) {
    paint_viewer_with(view, opts, (w, h), worked, base, labelled, None)
}

/// Paints the viewer's map as [`paint_viewer_worked`] does, reading what
/// `kept` holds of the maps painted before rather than the scan, and
/// keeping there what it reads ([`Kept`]): painted again at another size,
/// or in other colours, the map reads no entry it read before.
#[must_use]
pub fn paint_viewer_kept(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    (w, h): (u16, u16),
    worked: Worked<'_>,
    base: Base,
    labelled: bool,
    kept: KeptAt<'_>,
) -> (CellBuffer, Vec<Drawn>) {
    paint_viewer_with(view, opts, (w, h), worked, base, labelled, Some(kept))
}

/// [`paint_viewer_worked`], through `kept` where it is given.
fn paint_viewer_with(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    (w, h): (u16, u16),
    worked: Worked<'_>,
    base: Base,
    labelled: bool,
    kept: Option<KeptAt<'_>>,
) -> (CellBuffer, Vec<Drawn>) {
    let h = h.min(u16::MAX / 2);
    let mut buffer = CellBuffer::new(w, h);
    let labels = if labelled {
        Labels::Tiles
    } else {
        Labels::None
    };
    let drawn = paint_into(
        view,
        opts,
        h,
        &mut buffer,
        Painted {
            worked: Some(worked),
            base: Some(base),
            labels,
            kept,
        },
    );
    (buffer, drawn)
}

/// What the viewer keeps of the maps it painted, whatever their root, size
/// and colours, for the next it paints: each folder's children as its
/// block weighs them, which a layout at any size starts from, and the
/// entries and names the paints read besides (the tiles drawn, the titles,
/// the labels). None of it depends on the size or the colours, and the
/// scan does not change under the viewer. A folder's children are kept
/// once whatever map they are painted in, by the scan's ids; the entries
/// by the map's, as each map's view reads them.
///
/// Kept within bounds: [`KEPT_CHILDREN`] children's weights in all (a block
/// of more is read again for each layout, and one that does not fit has
/// the others forgotten), and [`KEPT_READS`] entries and names (forgotten
/// when there are more, and read again). After a failed read of a saved
/// scan nothing kept is read, as nothing read before is.
#[derive(Debug, Default)]
pub struct Kept {
    /// Each folder's children as its block weighs them, by its id in the
    /// scan, theirs too.
    blocks: RefCell<HashMap<u32, Rc<Weighed>>>,
    /// How many children's weights `blocks` holds.
    weighed: std::cell::Cell<usize>,
    /// The entries read besides the children weighed, by the map's root
    /// and their id in the map.
    nodes: RefCell<HashMap<(u32, u32), Node>>,
    /// The names read, by their id in the scan.
    names: RefCell<HashMap<u32, Rc<[u8]>>>,
}

/// The children's weights [`Kept`] holds at most, of all the folders: 64
/// MiB, a folder of four million files.
pub const KEPT_CHILDREN: usize = 1 << 22;

/// The entries, and the names, [`Kept`] holds at most: more tiles than a
/// map of a few hundred columns draws.
pub const KEPT_READS: usize = 1 << 14;

impl Kept {
    /// What it keeps for the map of the scan's entry `root`, whose view's
    /// id 0 is that entry.
    #[must_use]
    pub fn at(&self, root: u32) -> KeptAt<'_> {
        KeptAt { kept: self, root }
    }

    /// How many children's weights it holds, of all the folders.
    #[must_use]
    pub fn weighed(&self) -> usize {
        self.weighed.get()
    }

    /// The bytes it holds, near enough: the weights, the entries and the
    /// names.
    #[must_use]
    pub fn bytes(&self) -> usize {
        let names: usize = self.names.borrow().values().map(|n| n.len() + 24).sum();
        self.weighed() * std::mem::size_of::<(u64, u32)>()
            + self.nodes.borrow().len() * (std::mem::size_of::<Node>() + 8)
            + names
    }
}

/// What [`Kept`] holds for the map of one root ([`Kept::at`]).
#[derive(Debug, Clone, Copy)]
pub struct KeptAt<'k> {
    kept: &'k Kept,
    /// The map's root, its id in the scan.
    root: u32,
}

impl KeptAt<'_> {
    /// The children of `dir` in `view` (the map's) as its block weighs
    /// them: kept from a paint before, or read now and kept.
    fn weighed(
        self,
        view: &(impl TreeView + ?Sized),
        dir: &Node,
        opts: &PaintOpts<'_>,
    ) -> Rc<Weighed> {
        let at = dir.id + self.root;
        if let Some(weighed) = self.kept.blocks.borrow().get(&at) {
            return Rc::clone(weighed);
        }
        let weighed = Rc::new(Weighed::read(view, dir, opts, self.root));
        let n = weighed.entries.len();
        if n <= KEPT_CHILDREN {
            let mut blocks = self.kept.blocks.borrow_mut();
            if self.kept.weighed.get() + n > KEPT_CHILDREN {
                blocks.clear();
                self.kept.weighed.set(0);
            }
            blocks.insert(at, Rc::clone(&weighed));
            self.kept.weighed.set(self.kept.weighed.get() + n);
        }
        weighed
    }

    /// Entry `id` of `view` (the map's): kept from a paint before, or read
    /// now and kept.
    fn node(self, view: &(impl TreeView + ?Sized), id: u32) -> Node {
        if let Some(&node) = self.kept.nodes.borrow().get(&(self.root, id)) {
            return node;
        }
        let node = view.node(id);
        let mut nodes = self.kept.nodes.borrow_mut();
        if nodes.len() >= KEPT_READS {
            nodes.clear();
        }
        nodes.insert((self.root, id), node);
        node
    }

    /// The name of entry `id` of `view` (the map's): kept from a paint
    /// before, or read now and kept.
    fn name(self, view: &(impl TreeView + ?Sized), id: u32) -> Rc<[u8]> {
        let at = id + self.root;
        if let Some(name) = self.kept.names.borrow().get(&at) {
            return Rc::clone(name);
        }
        let name: Rc<[u8]> = Rc::from(view.name(id).as_ref());
        let mut names = self.kept.names.borrow_mut();
        if names.len() >= KEPT_READS {
            names.clear();
        }
        names.insert(at, Rc::clone(&name));
        name
    }
}

/// A folder's children as its block weighs them, in their order: those
/// that weigh something, each with its weight and its id in the scan; how
/// many weigh nothing, which every layout pools; and under `--pool-files`
/// its files as one item, their bytes, number and newest modification
/// time.
#[derive(Debug, Default)]
struct Weighed {
    entries: Vec<(u64, u32)>,
    weightless: usize,
    files: Option<(u64, u64, i64)>,
}

impl Weighed {
    /// The children of `dir` in `view`, weighed as `opts` weighs them, the
    /// view's id 0 the scan's `root`.
    fn read(
        view: &(impl TreeView + ?Sized),
        dir: &Node,
        opts: &PaintOpts<'_>,
        root: u32,
    ) -> Weighed {
        let size = opts.size;
        let mut weighed = Weighed::default();
        let mut files = (0u64, 0u64, i64::MIN);
        for id in children(view, dir) {
            let node = view.node(id);
            if opts.pool_files && !node.is_dir() {
                files.0 = files.0.saturating_add(node.counted(size));
                files.1 += 1;
                files.2 = files.2.max(node.max_mtime_ns);
                continue;
            }
            match node.counted(size) {
                0 => weighed.weightless += 1,
                weight => weighed.entries.push((weight, id + root)),
            }
        }
        if files.1 > 0 {
            weighed.files = Some(files);
        }
        weighed
    }

    /// The items to place in `dir`'s block, by the ids of the view whose id
    /// 0 is the scan's `root`, and their weights as the layout takes them:
    /// the same tiles, in the same order, and the same pool as the children
    /// read one by one give. The layout sorts the weights, keeping the
    /// order of equal ones, and pools every child that weighs nothing
    /// whatever its place, so one item stands in for all of those, last,
    /// and [`Weighed::pooled`] counts them back.
    fn items(&self, dir: u32, root: u32) -> (Vec<Item>, Vec<(u64, usize)>) {
        let mut items: Vec<Item> = self
            .entries
            .iter()
            .map(|&(_, id)| Item::Entry(id - root))
            .collect();
        let mut weights: Vec<(u64, usize)> = self
            .entries
            .iter()
            .enumerate()
            .map(|(i, &(weight, _))| (weight, i))
            .collect();
        let mut weightless = self.weightless;
        if let Some((bytes, count, newest)) = self.files {
            if bytes == 0 {
                weightless += 1;
            } else {
                weights.push((bytes, items.len()));
                items.push(Item::Files(dir, count, newest));
            }
        }
        if weightless > 0 {
            weights.push((0, items.len()));
        }
        (items, weights)
    }

    /// How many children the pool of `stood_in` items holds, the item
    /// standing in for those that weigh nothing among them.
    fn pooled(&self, stood_in: usize) -> usize {
        let weightless =
            self.weightless + usize::from(self.files.is_some_and(|(bytes, ..)| bytes == 0));
        if weightless > 0 {
            stood_in - 1 + weightless
        } else {
            stood_in
        }
    }
}

/// `class_of`, with no folder's dominant classes known.
fn unknown(class_of: &[Class]) -> Worked<'_> {
    Worked {
        class_of,
        dominant: &|_| None,
    }
}

/// How a map is painted besides its colours: each entry's class given
/// (`worked`) or worked out by the painter, with a `base` the viewer's map,
/// whose tiles the painter returns, the tiles labelled as `labels` says,
/// and what the viewer keeps of the maps of its root ([`Kept`]).
#[derive(Clone, Copy)]
struct Painted<'c> {
    worked: Option<Worked<'c>>,
    base: Option<Base>,
    labels: Labels,
    kept: Option<KeptAt<'c>>,
}

impl<'c> Painted<'c> {
    /// A map painted with nothing kept.
    fn of(worked: Option<Worked<'c>>, base: Option<Base>, labels: Labels) -> Painted<'c> {
        Painted {
            worked,
            base,
            labels,
            kept: None,
        }
    }
}

/// Paints the map into the top `h` rows of `buffer` (at most 32767), as
/// wide as the buffer, as `how` says.
fn paint_into(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    h: u16,
    buffer: &mut CellBuffer,
    how: Painted<'_>,
) -> Vec<Drawn> {
    let Painted {
        worked,
        base,
        labels,
        kept,
    } = how;
    // After a failed read of a saved scan, nothing kept is read: the scan
    // reads as empty from then on, as it would without it.
    let kept = kept.filter(|_| !failed(view));
    let (w, h) = (buffer.width(), h.min(u16::MAX / 2).min(buffer.height()));
    let h_units = h * 2;
    let mut painter = Painter {
        view,
        opts,
        w,
        h_units,
        units: vec![
            Unit {
                color: opts.pack.roles.base,
                depth: 0,
            };
            usize::from(w) * usize::from(h_units)
        ],
        overlay: vec![None; usize::from(w) * usize::from(h)],
        class_of: worked.map_or_else(
            || Cow::Owned(classes_of(view, opts.classes)),
            |w| Cow::Borrowed(w.class_of),
        ),
        known: worked.map(|w| w.dominant),
        labels,
        drawn: base.map(|_| Vec::new()),
        depth_base: base.map_or(0, |b| b.depth),
        kept,
    };
    if !view.is_empty() && w > 0 && h > 0 {
        let root = painter.node(0);
        let area = Rect::new(0, 0, w, h_units);
        // Below the scan's root every tile is inside one top-level folder.
        let folder = base
            .and_then(|b| b.folder)
            .filter(|_| painter.depth_base > 0);
        if root.is_dir() {
            painter.block(&root, area, 0, folder);
        } else {
            painter.leaf(&root, area, 1, 0, folder, true);
        }
    }
    painter.compose(h, buffer);
    painter.drawn.unwrap_or_default()
}

/// Each entry's class by pre-order id, as `by-type` reads it
/// ([`classify`]), so the tiles agree with the legend. Grown as the ids are
/// read, in order: a saved scan's `n_entries` is not held to its rows, and
/// a walk stops at the first id no row holds, so the list is as long as
/// the rows read, whatever the count says.
#[must_use]
pub fn classes_of(view: &(impl TreeView + ?Sized), classes: &Classes) -> Vec<Class> {
    let mut out = Vec::new();
    classify(view, classes, |node, class| {
        if node.id as usize == out.len() {
            out.push(class);
        }
    });
    out
}

/// [`classes_of`], and in the same pass each folder's dominant classes
/// ([`Dominant`]), tallied bottom-up by `size`: a file's bytes go to the
/// tallies of the folder open above it, its own files' too when the file
/// is one of them, and a folder's whole tally to its parent's when the
/// pass leaves it. `each` sees every entry with its class, in id order,
/// for what else the pass should count (the viewer's legend). A folder the
/// pass does not read to its end, a saved scan's rows failing part way,
/// is left out, and [`dominant`] answers for it.
pub fn classify_scan(
    view: &(impl TreeView + ?Sized),
    classes: &Classes,
    size: SizeKind,
    mut each: impl FnMut(&Node, Class),
) -> Classified {
    let mut out = Classified::default();
    let mut open: Vec<Open> = Vec::new();
    let mut seen = None;
    classify(view, classes, |node, class| {
        if node.id as usize == out.class_of.len() {
            out.class_of.push(class);
        }
        seen = Some(node.id);
        close(&mut open, node.id, &mut out.dominant);
        if node.is_dir() {
            open.push(Open {
                id: node.id,
                files_end: node.files_end,
                last_id: node.last_id,
                tree: [0; 7],
                own: [0; 7],
            });
        } else if let Some(dir) = open.last_mut() {
            let i = class_index(class);
            let bytes = node.counted(size);
            dir.tree[i] = dir.tree[i].saturating_add(bytes);
            if node.id <= dir.files_end {
                dir.own[i] = dir.own[i].saturating_add(bytes);
            }
        }
        each(node, class);
    });
    // The folders still open end with the scan: whole where the pass read
    // to their last id.
    while let Some(dir) = open.pop() {
        if seen.is_some_and(|seen| dir.last_id <= seen) {
            finish(&dir, &mut open, &mut out.dominant);
        }
    }
    out
}

/// A folder the pass is inside: its ids, and its tallies of bytes by class
/// ([`Class::ALL`]'s order), of its whole subtree read so far and of its
/// own files.
struct Open {
    id: u32,
    files_end: u32,
    last_id: u32,
    tree: [u64; 7],
    own: [u64; 7],
}

/// Ends the folders in `open` that end before `id`.
fn close(open: &mut Vec<Open>, id: u32, dominant: &mut HashMap<u32, Dominant>) {
    while open.last().is_some_and(|dir| dir.last_id < id) {
        if let Some(dir) = open.pop() {
            finish(&dir, open, dominant);
        }
    }
}

/// Notes `dir`'s dominant classes and adds its tally to its parent's, the
/// folder open above it.
fn finish(dir: &Open, open: &mut [Open], dominant: &mut HashMap<u32, Dominant>) {
    dominant.insert(
        dir.id,
        Dominant {
            tree: most(&dir.tree),
            own: most(&dir.own),
        },
    );
    if let Some(parent) = open.last_mut() {
        for (sum, bytes) in parent.tree.iter_mut().zip(dir.tree) {
            *sum = sum.saturating_add(bytes);
        }
    }
}

/// `class`'s place in [`Class::ALL`], the tallies' order.
fn class_index(class: Class) -> usize {
    Class::ALL.iter().position(|&c| c == class).unwrap_or(6)
}

/// The class of the most bytes in `bytes` (by [`Class::ALL`]'s place), the
/// first of equals; `other` when there are none.
fn most(bytes: &[u64; 7]) -> Class {
    let best = (0..7)
        .max_by_key(|&i| (bytes[i], usize::MAX - i))
        .unwrap_or(6);
    if bytes[best] == 0 {
        Class::Other
    } else {
        Class::ALL[best]
    }
}

/// A tile to place: an entry, or the pooled files of a directory.
#[derive(Debug, Clone, Copy)]
enum Item {
    Entry(u32),
    /// A directory's files, under `--pool-files`: the directory's id, the
    /// number of files, the newest's modification time.
    Files(u32, u64, i64),
}

impl<V: TreeView + ?Sized> Painter<'_, '_, '_, V> {
    /// Lays out `dir`'s children in `area` (units) and paints each; `depth`
    /// is `dir`'s, `folder` the index of the top-level folder above.
    fn block(&mut self, dir: &Node, area: Rect, depth: u32, folder: Option<usize>) {
        if area.w == 0 || area.h == 0 {
            return;
        }
        // The children as kept, or read one by one.
        let (items, weights, weighed) = if let Some(kept) = self.kept {
            let weighed = kept.weighed(self.view, dir, self.opts);
            let (items, weights) = weighed.items(dir.id, kept.root);
            (items, weights, Some(weighed))
        } else {
            let (items, weights) = self.children(dir);
            (items, weights, None)
        };
        let laid = layout(
            &weights,
            area,
            Algorithm::Squarify,
            self.opts.min_tile.max(1),
        );
        // The scan's root places the top-level folders; a zoomed map's
        // root is inside one already.
        let places = depth == 0 && self.depth_base == 0;
        for (order, tile) in laid.tiles.iter().enumerate() {
            let tint = order % 2 == 1;
            match items[tile.id] {
                Item::Entry(id) => {
                    let node = self.node(id);
                    let folder = folder.or(places.then_some(order));
                    let kind = if node.is_dir() {
                        let open = self.opts.depth.is_none_or(|cap| node.depth < cap.max(1));
                        self.folder(&node, tile.rect, folder, tint, open)
                    } else {
                        self.leaf(&node, tile.rect, node.depth, order, folder, true);
                        DrawnKind::Leaf
                    };
                    self.record(id, dir.id, tile.rect, kind);
                }
                Item::Files(dir_id, count, newest) => {
                    // Coloured as `--color-by` colours one of the files:
                    // by the class of most of their bytes, the top-level
                    // folder, their depth, or the newest's age; under
                    // lscolors as a folder is.
                    let class = self.dominant(dir_id, true);
                    let files = Node {
                        max_mtime_ns: newest,
                        ..*dir
                    };
                    let folder = folder.or(places.then_some(order));
                    let base = tile_color(
                        self.view,
                        self.opts,
                        &files,
                        class,
                        depth + 1 + self.depth_base,
                        folder,
                    );
                    let color = self.tinted(base, tint);
                    self.fill(tile.rect, color, clamp_depth(depth + 1));
                    let label = match count {
                        1 => "1 file".to_owned(),
                        _ => format!("{count} files"),
                    };
                    self.label(tile.rect, &label, None, color, class);
                    self.record(dir_id, dir_id, tile.rect, DrawnKind::Files);
                }
            }
        }
        if let Some(small) = laid.small {
            let color = self.opts.pack.class(Class::Other);
            self.fill(small.rect, color, clamp_depth(depth + 1));
            let pooled = weighed.map_or(small.ids.len(), |w| w.pooled(small.ids.len()));
            let label = format!("+{pooled} small");
            self.label(small.rect, &label, None, color, Class::Other);
            self.record(dir.id, dir.id, small.rect, DrawnKind::Small);
        }
    }

    /// The items to place in `dir`'s block, read one by one, and their
    /// weights: its children, under `--pool-files` its folders and one item
    /// for its files.
    fn children(&self, dir: &Node) -> (Vec<Item>, Vec<(u64, usize)>) {
        let size = self.opts.size;
        let mut items: Vec<Item> = Vec::new();
        let mut weights: Vec<(u64, usize)> = Vec::new();
        // Under --pool-files: the files' bytes, their number, the newest's
        // modification time.
        let mut pooled_files = (0u64, 0u64, i64::MIN);
        for id in children(self.view, dir) {
            let node = self.view.node(id);
            if self.opts.pool_files && !node.is_dir() {
                pooled_files.0 = pooled_files.0.saturating_add(node.counted(size));
                pooled_files.1 += 1;
                pooled_files.2 = pooled_files.2.max(node.max_mtime_ns);
                continue;
            }
            weights.push((node.counted(size), items.len()));
            items.push(Item::Entry(id));
        }
        if pooled_files.1 > 0 {
            weights.push((pooled_files.0, items.len()));
            items.push(Item::Files(dir.id, pooled_files.1, pooled_files.2));
        }
        (items, weights)
    }

    /// Entry `id`: kept from a paint before, or read now.
    fn node(&self, id: u32) -> Node {
        match self.kept {
            Some(kept) => kept.node(self.view, id),
            None => self.view.node(id),
        }
    }

    /// The name of entry `id`: kept from a paint before, or read now.
    fn name(&self, id: u32) -> Cow<'_, [u8]> {
        match self.kept {
            Some(kept) => Cow::Owned(kept.name(self.view, id).to_vec()),
            None => self.view.name(id),
        }
    }

    /// Names a tile drawn, when the viewer asks for them.
    fn record(&mut self, id: u32, parent: u32, rect: Rect, kind: DrawnKind) {
        if let Some(drawn) = &mut self.drawn {
            drawn.push(Drawn {
                id,
                parent,
                rect,
                kind,
            });
        }
    }

    /// Paints directory `node` in `rect`: a box, a gutter group or a leaf,
    /// by its size in cells. A folder that does not `open` (at the
    /// `--depth` cap) keeps its box, filled as a leaf, or is a leaf.
    fn folder(
        &mut self,
        node: &Node,
        rect: Rect,
        folder: Option<usize>,
        tint: bool,
        open: bool,
    ) -> DrawnKind {
        let (top, rows) = cell_rows(rect);
        let cols = rect.w;
        let depth = node.depth;
        let boxed = if depth <= 1 {
            cols >= 6 && rows >= 3
        } else {
            cols >= 7 && rows >= 4
        };
        if boxed {
            // The box's own background, with the half units its cells do
            // not cover.
            self.fill(rect, self.opts.pack.roles.base, clamp_depth(depth));
            let border = match depth {
                0 | 1 => self.opts.pack.roles.overlay1,
                2 => self.opts.pack.roles.surface2,
                _ => self.opts.pack.roles.surface1,
            };
            self.outline(rect.x, top, cols, rows, border);
            if depth <= 1 {
                self.title(node, rect.x, top, cols);
            }
            let inner = Rect::new(
                rect.x + 1,
                (top + 1) * 2,
                cols.saturating_sub(2),
                rows.saturating_sub(2) * 2,
            );
            if open {
                self.block(node, inner, depth, folder);
            } else {
                // The title names a depth-1 box already.
                self.leaf(node, inner, depth, usize::from(tint), folder, depth > 1);
            }
            DrawnKind::Box { open }
        } else if open && cols >= 3 && rows >= 2 {
            let crust = self.opts.pack.roles.crust;
            self.fill(
                Rect::new(rect.x, rect.y, rect.w, 1),
                crust,
                clamp_depth(depth),
            );
            self.fill(
                Rect::new(rect.x, rect.y, 1, rect.h),
                crust,
                clamp_depth(depth),
            );
            let inner = Rect::new(rect.x + 1, rect.y + 1, rect.w - 1, rect.h - 1);
            self.block(node, inner, depth, folder);
            DrawnKind::Gutter
        } else {
            let order = usize::from(tint);
            self.leaf(node, rect, depth, order, folder, true);
            DrawnKind::Leaf
        }
    }

    /// Paints `node` as one tile, labelled when `labelled`: a file, or a
    /// folder too small to open or at the `--depth` cap.
    fn leaf(
        &mut self,
        node: &Node,
        rect: Rect,
        depth: u32,
        order: usize,
        folder: Option<usize>,
        labelled: bool,
    ) {
        // `get`: the view keeps every id below its length, and a class past
        // it would be a damaged index's, which the verb reports.
        let class = if node.is_dir() {
            self.dominant(node.id, false)
        } else {
            self.class_of
                .get(node.id as usize)
                .copied()
                .unwrap_or(Class::Other)
        };
        let base = color_of(
            self.opts,
            node,
            class,
            depth + self.depth_base,
            folder,
            || self.name(node.id),
        );
        let color = self.tinted(base, order % 2 == 1);
        self.fill(rect, color, clamp_depth(depth));
        if !labelled || self.labels == Labels::None {
            return;
        }
        let mut name = String::from_utf8_lossy(&self.name(node.id)).into_owned();
        if node.is_dir() {
            name.push('/');
        }
        let size = compact(node.size(self.opts.size));
        self.label(rect, &name, Some(&size), color, class);
    }

    /// The class holding most of the bytes under directory `id`; only its
    /// own files with `own_files`: the viewer's, where it worked it out.
    fn dominant(&self, id: u32, own_files: bool) -> Class {
        match self.known.and_then(|known| known(id)) {
            Some(found) if own_files => found.own,
            Some(found) => found.tree,
            None => dominant(self.view, &self.class_of, self.opts.size, id, own_files),
        }
    }

    /// `color`, mixed 20% toward the base for every second sibling.
    fn tinted(&self, color: Color, tint: bool) -> Color {
        if tint {
            color.mix(self.opts.pack.roles.base, TINT)
        } else {
            color
        }
    }

    /// Fills the units of `rect` with `color`.
    fn fill(&mut self, rect: Rect, color: Color, depth: u8) {
        for y in rect.y..rect.y.saturating_add(rect.h).min(self.h_units) {
            for x in rect.x..rect.x.saturating_add(rect.w).min(self.w) {
                self.units[usize::from(y) * usize::from(self.w) + usize::from(x)] =
                    Unit { color, depth };
            }
        }
    }

    /// Sets the overlay cell at column `x`, row `y`.
    fn put(&mut self, x: u16, y: u16, cell: Cell) {
        if x < self.w && y < self.h_units / 2 {
            self.overlay[usize::from(y) * usize::from(self.w) + usize::from(x)] = Some(cell);
        }
    }

    /// Outlines the cells from column `x`, row `top`, `cols` by `rows`.
    fn outline(&mut self, x: u16, top: u16, cols: u16, rows: u16, color: Color) {
        let (h, v, corners) = match self.opts.glyphs {
            Glyphs::Unicode => ('─', '│', ['┌', '┐', '└', '┘']),
            Glyphs::Ascii => ('-', '|', ['+', '+', '+', '+']),
        };
        let base = self.opts.pack.roles.base;
        let cell = |ch| Cell {
            ch,
            fg: color,
            bg: base,
            ..Cell::default()
        };
        let (right, bottom) = (x + cols - 1, top + rows - 1);
        for cx in x + 1..right {
            self.put(cx, top, cell(h));
            self.put(cx, bottom, cell(h));
        }
        for cy in top + 1..bottom {
            self.put(x, cy, cell(v));
            self.put(right, cy, cell(v));
        }
        self.put(x, top, cell(corners[0]));
        self.put(right, top, cell(corners[1]));
        self.put(x, bottom, cell(corners[2]));
        self.put(right, bottom, cell(corners[3]));
    }

    /// The title of a depth-1 box: ` name · size ` on its top border, bold
    /// on the base colour, the name alone (then truncated with `…`) when
    /// the whole title does not fit in the width less 6.
    fn title(&mut self, node: &Node, x: u16, top: u16, cols: u16) {
        let name = String::from_utf8_lossy(&self.name(node.id)).into_owned();
        let room = usize::from(cols.saturating_sub(6));
        let dot = match self.opts.glyphs {
            Glyphs::Unicode => "·",
            Glyphs::Ascii => "-",
        };
        let full = format!("{name} {dot} {}", compact(node.size(self.opts.size)));
        let ascii = self.opts.glyphs == Glyphs::Ascii;
        // The outline alone where not one character of the name fits.
        let text = if columns(&full, ascii) <= room {
            full
        } else {
            match cut_name(&name, room, self.opts.glyphs) {
                Some(cut) => cut,
                None => return,
            }
        };
        let pack = self.opts.pack;
        let label = format!(" {text} ");
        let max = u16::try_from(room + 2).unwrap_or(u16::MAX);
        lay_out(&label, max, ascii, |i, ch, marks| {
            self.put(
                x + 2 + i,
                top,
                Cell {
                    ch,
                    marks,
                    fg: pack.roles.text,
                    bg: pack.roles.base,
                    bold: true,
                },
            );
        });
    }

    /// Labels a tile: `  name ` on its first full row when it is at least 5
    /// columns wide, `  size ` on the next when it is at least 8×2 cells.
    /// With shades, the name carries the class letter.
    fn label(&mut self, rect: Rect, name: &str, size: Option<&str>, fill: Color, class: Class) {
        let (top, rows) = cell_rows(rect);
        let floor = match self.labels {
            Labels::None => return,
            Labels::Static => (5, 1),
            Labels::Tiles => (8, 2),
        };
        if rect.w < floor.0 || rows < floor.1 {
            return;
        }
        let pack = self.opts.pack;
        let fg = if pack.shades {
            Color::Reset
        } else {
            readable(fill, pack)
        };
        let room = usize::from(rect.w.saturating_sub(3));
        let ascii = self.opts.glyphs == Glyphs::Ascii;
        // No label where not one character of the name fits; with shades,
        // the class letter alone.
        let name = if pack.shades {
            let key = class_key(class);
            match cut_name(name, room.saturating_sub(2), self.opts.glyphs) {
                Some(cut) => format!("{key} {cut}"),
                None => key.to_string(),
            }
        } else {
            match cut_name(name, room, self.opts.glyphs) {
                Some(cut) => cut,
                None => return,
            }
        };
        let mut lines = vec![name];
        if let Some(size) = size
            && rect.w >= 8
            && rows >= 2
        {
            lines.push(truncate(size, room, self.opts.glyphs));
        }
        for (row, text) in lines.iter().enumerate() {
            let y = top + u16::try_from(row).unwrap_or(0);
            let line = format!("  {text} ");
            let max = rect.w.min(self.w.saturating_sub(rect.x));
            lay_out(&line, max, ascii, |i, ch, marks| {
                let x = rect.x + i;
                let bg = if pack.shades {
                    Color::Reset
                } else {
                    self.units[usize::from(y * 2) * usize::from(self.w) + usize::from(x)].color
                };
                self.put(
                    x,
                    y,
                    Cell {
                        ch,
                        marks,
                        fg,
                        bg,
                        bold: false,
                    },
                );
            });
        }
    }

    /// The units and the overlay as the top `h` rows of `buffer`: half
    /// blocks, whole cells or shades, the overlay on top.
    fn compose(&self, h: u16, buffer: &mut CellBuffer) {
        let shades = match self.opts.glyphs {
            Glyphs::Unicode => ['░', '▒', '▓', '█'],
            Glyphs::Ascii => ['-', '+', '=', '#'],
        };
        for y in 0..h {
            for x in 0..self.w {
                let i = usize::from(y) * usize::from(self.w) + usize::from(x);
                let top = self.units[usize::from(y * 2) * usize::from(self.w) + usize::from(x)];
                let bottom =
                    self.units[usize::from(y * 2 + 1) * usize::from(self.w) + usize::from(x)];
                let cell = if let Some(cell) = self.overlay[i] {
                    cell
                } else if self.opts.pack.shades {
                    let ch = if top.depth == 0 {
                        ' '
                    } else {
                        shades[usize::from(top.depth - 1) % shades.len()]
                    };
                    Cell {
                        ch,
                        ..Cell::default()
                    }
                } else if top.color == bottom.color || self.opts.glyphs == Glyphs::Ascii {
                    Cell {
                        bg: top.color,
                        ..Cell::default()
                    }
                } else {
                    Cell {
                        ch: '▀',
                        fg: top.color,
                        bg: bottom.color,
                        ..Cell::default()
                    }
                };
                if let Some(slot) = buffer.get_mut(x, y) {
                    *slot = cell;
                }
            }
        }
    }
}

/// The class holding most of the bytes under directory `id`, each entry's
/// class in `class_of`; only its own files with `own_files`.
#[must_use]
pub fn dominant(
    view: &(impl TreeView + ?Sized),
    class_of: &[Class],
    size: SizeKind,
    id: u32,
    own_files: bool,
) -> Class {
    let dir = view.node(id);
    let last = if own_files {
        dir.files_end
    } else {
        dir.last_id
    };
    let mut bytes = [0u64; 7];
    for child in ids(view, id + 1, last) {
        let node = view.node(child);
        if !node.is_dir() {
            let i = class_of.get(child as usize).map_or(6, |&c| class_index(c));
            bytes[i] = bytes[i].saturating_add(node.counted(size));
        }
    }
    most(&bytes)
}

/// [`dominant`]'s two answers for directory `id`, of its subtree and of its
/// own files, from one walk of its subtree.
#[must_use]
pub fn dominants(
    view: &(impl TreeView + ?Sized),
    class_of: &[Class],
    size: SizeKind,
    id: u32,
) -> Dominant {
    let dir = view.node(id);
    let (mut tree, mut own) = ([0u64; 7], [0u64; 7]);
    for child in ids(view, id + 1, dir.last_id) {
        let node = view.node(child);
        if !node.is_dir() {
            let i = class_of.get(child as usize).map_or(6, |&c| class_index(c));
            let bytes = node.counted(size);
            tree[i] = tree[i].saturating_add(bytes);
            if child <= dir.files_end {
                own[i] = own[i].saturating_add(bytes);
            }
        }
    }
    Dominant {
        tree: most(&tree),
        own: most(&own),
    }
}

/// The colour `--color-by` gives a tile: `node`, of `class`, at `depth`,
/// under the top-level folder of index `folder`.
#[must_use]
pub fn tile_color(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    node: &Node,
    class: Class,
    depth: u32,
    folder: Option<usize>,
) -> Color {
    color_of(opts, node, class, depth, folder, || view.name(node.id))
}

/// [`tile_color`], the name of `node` read from `name` where the colours
/// need it (`lscolors`, a file's).
fn color_of<'n>(
    opts: &PaintOpts<'_>,
    node: &Node,
    class: Class,
    depth: u32,
    folder: Option<usize>,
    name: impl FnOnce() -> Cow<'n, [u8]>,
) -> Color {
    let pack = opts.pack;
    match &opts.color_by {
        ColorBy::Type => pack.class(class),
        ColorBy::Folder => pack.cycle[folder.unwrap_or(0) % pack.cycle.len()],
        ColorBy::Level => pack.cycle[depth as usize % pack.cycle.len()],
        ColorBy::Age => pack.age[age_step(opts.now, node.max_mtime_ns)],
        ColorBy::LsColors(_) if node.is_dir() => pack.class(class),
        ColorBy::LsColors(table) => table
            .of(&name(), node.mode)
            .unwrap_or_else(|| pack.class(class)),
    }
}

/// The whole cell rows inside `rect`: the first, and how many.
fn cell_rows(rect: Rect) -> (u16, u16) {
    let top = rect.y.div_ceil(2);
    // The bottom edge, (y + h) / 2, without overflow.
    let bottom = rect.y.midpoint(rect.h);
    (top, bottom.saturating_sub(top))
}

fn clamp_depth(depth: u32) -> u8 {
    u8::try_from(depth.clamp(1, 255)).unwrap_or(u8::MAX)
}

/// The age ramp's step for a time: a day, a week, a month, a year, older.
#[must_use]
pub fn age_step(now: i64, mtime: i64) -> usize {
    const DAY: i64 = 86_400_000_000_000;
    let age = now.saturating_sub(mtime);
    [DAY, 7 * DAY, 30 * DAY, 365 * DAY]
        .iter()
        .position(|&limit| age < limit)
        .unwrap_or(4)
}

/// A class's key letter, as the legend and the shades labels show it.
#[must_use]
pub fn class_key(class: Class) -> char {
    match class {
        Class::Code => 'c',
        Class::Media => 'm',
        Class::Archives => 'a',
        Class::Data => 'd',
        Class::Binaries => 'b',
        Class::Docs => 'o',
        Class::Other => 'x',
    }
}

/// A size as the map prints it: `1.8G`, `932M`, `12K`, `512B`; what rounds
/// to 1024 of a unit is the next (`1.0M`), and the largest is `16E`.
#[must_use]
pub fn compact(bytes: u64) -> String {
    const UNITS: [&str; 7] = ["B", "K", "M", "G", "T", "P", "E"];
    let mut unit = 0;
    let mut divisor = 1u64;
    while bytes / divisor >= 1024 && unit + 1 < UNITS.len() {
        divisor *= 1024;
        unit += 1;
    }
    let whole = (u128::from(bytes) + u128::from(divisor) / 2) / u128::from(divisor);
    if whole >= 1024 && unit + 1 < UNITS.len() {
        divisor *= 1024;
        unit += 1;
    }
    if unit > 0 && bytes / divisor < 10 {
        let tenths = (u128::from(bytes) * 10 + u128::from(divisor) / 2) / u128::from(divisor);
        if tenths < 100 {
            return format!("{}.{}{}", tenths / 10, tenths % 10, UNITS[unit]);
        }
    }
    let whole = (u128::from(bytes) + u128::from(divisor) / 2) / u128::from(divisor);
    format!("{whole}{}", UNITS[unit])
}

/// `text` cut to `room` columns as it is drawn, the last one `…` (`~` in
/// ASCII) when cut. What it returns is still the text's own characters, cut
/// between two glyphs, never inside the escape one is drawn as nor between
/// a character and the marks on it: whatever draws it shows each escape
/// once, and each glyph as it is in the whole text.
#[must_use]
pub fn truncate(text: &str, room: usize, style: Glyphs) -> String {
    let ascii = style == Glyphs::Ascii;
    if columns(text, ascii) <= room {
        return text.to_owned();
    }
    if room == 0 {
        return String::new();
    }
    let mut end = 0;
    let mut used = 0;
    for (range, width) in pieces(text, ascii) {
        if used + width > room - 1 {
            break;
        }
        used += width;
        end = range.end;
    }
    let mut cut = text[..end].to_owned();
    cut.push(ellipsis(style));
    cut
}

/// `text` cut to `room` columns from the front, the first one `…` (`~` in
/// ASCII) when cut: the end of a path is what tells it apart. Cut between
/// two glyphs, as [`truncate`] cuts, so no mark is left to ride on the `…`.
#[must_use]
pub fn truncate_start(text: &str, room: usize, style: Glyphs) -> String {
    let ascii = style == Glyphs::Ascii;
    if columns(text, ascii) <= room {
        return text.to_owned();
    }
    if room == 0 {
        return String::new();
    }
    let mut start = text.len();
    let mut used = 0;
    for (range, width) in pieces(text, ascii).into_iter().rev() {
        if used + width > room - 1 {
            break;
        }
        used += width;
        start = range.start;
    }
    let mut cut = String::from(ellipsis(style));
    cut.push_str(&text[start..]);
    cut
}

/// `text` cut to `room` columns as [`truncate`] cuts it; `None` where the
/// cut keeps none of its characters, and would show only the `…`.
fn cut_name(text: &str, room: usize, style: Glyphs) -> Option<String> {
    let cut = truncate(text, room, style);
    let none_kept = cut.is_empty() || (cut != text && cut.len() == ellipsis(style).len_utf8());
    (!none_kept).then_some(cut)
}

/// What a cut ends or starts with.
fn ellipsis(style: Glyphs) -> char {
    match style {
        Glyphs::Unicode => '…',
        Glyphs::Ascii => '~',
    }
}

/// The colour of a label on `fill`. The drawing rule, crust on light fills
/// (luminance above 0.18) and text otherwise, assumes crust is the darker
/// of the two, as it is in every dark pack; where it is not (the light
/// pack's text and crust are both dark), the most readable of the pack's
/// text, crust and base colours; on an ANSI colour, black or bright white,
/// whichever reads better; the text colour on the terminal's own
/// background.
pub(crate) fn readable(fill: Color, pack: &Pack) -> Color {
    let (text, crust) = (pack.roles.text, pack.roles.crust);
    let candidates: Vec<Color> = match fill {
        Color::Rgb(..) => {
            if let (Some(behind), Some(dark), Some(light)) =
                (luminance(fill), luminance(crust), luminance(text))
                && dark < light
            {
                return if behind > 0.18 { crust } else { text };
            }
            vec![text, crust, pack.roles.base]
        }
        Color::Ansi(_) => vec![Color::Ansi(0), Color::Ansi(15)],
        Color::Reset => return text,
    };
    let Some(behind) = luminance(fill) else {
        return text;
    };
    let contrast = |c: &Color| {
        luminance(*c).map(|l| {
            let (hi, lo) = if l > behind { (l, behind) } else { (behind, l) };
            (hi + 0.05) / (lo + 0.05)
        })
    };
    candidates
        .iter()
        .filter_map(|c| contrast(c).map(|ratio| (ratio, *c)))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(text, |(_, c)| c)
}

/// A colour's relative luminance, an ANSI colour's as xterm shows it.
fn luminance(color: Color) -> Option<f64> {
    let (r, g, b) = rgb(color)?;
    Color::Rgb(r, g, b).luminance()
}

/// A colour's red, green and blue: an ANSI colour's as xterm shows it;
/// `None` for the terminal's own.
pub(crate) fn rgb(color: Color) -> Option<(u8, u8, u8)> {
    const XTERM: [(u8, u8, u8); 16] = [
        (0, 0, 0),
        (205, 0, 0),
        (0, 205, 0),
        (205, 205, 0),
        (0, 0, 238),
        (205, 0, 205),
        (0, 205, 205),
        (229, 229, 229),
        (127, 127, 127),
        (255, 0, 0),
        (0, 255, 0),
        (255, 255, 0),
        (92, 92, 255),
        (255, 0, 255),
        (0, 255, 255),
        (255, 255, 255),
    ];
    match color {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        Color::Ansi(n) => Some(XTERM[usize::from(n % 16)]),
        Color::Reset => None,
    }
}

/// The lines under the map.
#[derive(Debug, Clone, Default)]
pub struct Footer {
    /// Each class's share of the scan, largest first.
    pub legend: Vec<(Class, f64)>,
    /// The scan's totals.
    pub summary: String,
    /// The first warning, if any.
    pub warning: Option<String>,
    /// The next commands.
    pub next: String,
}

/// The whole frame: the map of `w` columns and `rows − 5` rows, then the
/// legend, the summary, a warning and the next commands, leaving the last
/// row for the prompt; below 60×12, the summary alone.
#[must_use]
pub fn frame(
    view: &(impl TreeView + ?Sized),
    opts: &PaintOpts<'_>,
    footer: &Footer,
    w: u16,
    rows: u16,
) -> CellBuffer {
    let pack = opts.pack;
    let ascii = opts.glyphs == Glyphs::Ascii;
    if w < 60 || rows < 12 {
        let mut buffer = CellBuffer::new(w, 1);
        buffer.text(0, 0, &footer.summary, w, pack.roles.text, false, ascii);
        return buffer;
    }
    let map_rows = rows - 5;
    let mut buffer = CellBuffer::new(w, map_rows + 4);
    paint_into(
        view,
        opts,
        map_rows,
        &mut buffer,
        Painted::of(None, None, Labels::Static),
    );
    // The legend: `■ code 61%` per class, the swatch in its colour.
    let mut x = 2u16;
    let y = map_rows;
    for &(class, pct) in &footer.legend {
        let swatch = match (pack.shades, opts.glyphs) {
            (true, _) => class_key(class),
            (false, Glyphs::Unicode) => '■',
            (false, Glyphs::Ascii) => '#',
        };
        let text = format!(" {} {pct:.0}%  ", class.as_str());
        let needed = u16::try_from(text.chars().count() + 1).unwrap_or(u16::MAX);
        if x + needed > w {
            break;
        }
        let swatch = swatch.to_string();
        buffer.text(x, y, &swatch, 1, pack.class(class), false, ascii);
        buffer.text(x + 1, y, &text, w - x - 1, pack.roles.subtext, false, ascii);
        x += needed;
    }
    buffer.text(0, y + 1, &footer.summary, w, pack.roles.text, false, ascii);
    if let Some(warning) = &footer.warning {
        buffer.text(0, y + 2, warning, w, pack.roles.red, false, ascii);
    }
    buffer.text(0, y + 3, &footer.next, w, pack.roles.subtext, false, ascii);
    buffer
}

#[cfg(test)]
mod tests {
    use super::{Glyphs, compact, luminance, readable, truncate};
    use crate::cells::Color;
    use crate::packs::Pack;
    use crate::width::{columns, glyphs};

    #[test]
    fn p1_map_02_labels_read_on_every_fill() {
        let contrast = |a: Color, b: Color| {
            let (x, y) = (luminance(a).unwrap(), luminance(b).unwrap());
            (x.max(y) + 0.05) / (x.min(y) + 0.05)
        };
        // The light pack's text and crust are both dark: on its dark
        // binaries purple a label takes the light base.
        let light = Pack::named("light").unwrap();
        let purple = Color::hex("#7b1fa2").unwrap();
        assert!(contrast(readable(purple, &light), purple) >= 4.5);
        // On the 16 ANSI colours, black on light ones, white on dark ones.
        let native = Pack::named("terminal-native").unwrap();
        assert_eq!(readable(Color::Ansi(6), &native), Color::Ansi(0));
        assert_eq!(readable(Color::Ansi(4), &native), Color::Ansi(15));
        // Mocha keeps crust on light fills and text on dark ones.
        let mocha = Pack::named("mocha").unwrap();
        assert_eq!(
            readable(mocha.class(crate::paint::Class::Code), &mocha),
            mocha.roles.crust
        );
        assert_eq!(readable(mocha.roles.base, &mocha), mocha.roles.text);
        // Mocha's other (#6c7086, luminance 0.165) is not light: text, as
        // the rule says, though crust would contrast a little more.
        let other = mocha.class(crate::paint::Class::Other);
        assert!(luminance(other).unwrap() < 0.18);
        assert_eq!(readable(other, &mocha), mocha.roles.text);
    }

    #[test]
    fn p1_map_02_sizes_print_compactly() {
        assert_eq!(compact(0), "0B");
        assert_eq!(compact(512), "512B");
        assert_eq!(compact(1_900_000_000), "1.8G");
        assert_eq!(compact(977_272_832), "932M");
        assert_eq!(compact(12 << 20), "12M");
        assert_eq!(compact(10_239), "10K");
        assert_eq!(truncate("node_modules", 6, Glyphs::Unicode), "node_…");
        assert_eq!(truncate("node_modules", 6, Glyphs::Ascii), "node_~");
        assert_eq!(truncate("src", 6, Glyphs::Unicode), "src");
        // Cut in columns: a CJK character takes two.
        assert_eq!(truncate("写真フォルダ", 6, Glyphs::Unicode), "写真…");
        assert_eq!(
            truncate("e\u{301}e\u{301}e\u{301}", 3, Glyphs::Unicode),
            "e\u{301}e\u{301}e\u{301}"
        );
    }

    #[test]
    fn p5_cli_13_a_cut_name_is_its_own_characters_so_its_escapes_are_drawn_once() {
        let drawn = |text: &str, ascii: bool| -> String {
            glyphs(text, ascii).iter().map(|g| g.ch).collect()
        };
        // Cut by the columns each takes as drawn, an escape counted whole.
        for (name, room, cut, shown) in [
            ("c0-\u{1b}[31mRED-tail", 10, "c0-\u{1b}[3…", "c0-\\x1b[3…"),
            ("bs-\\x1b-tail", 9, "bs-\\x1b…", "bs-\\\\x1b…"),
            ("zw-a\u{200b}b-tail", 12, "zw-a\u{200b}b…", "zw-a\\x200bb…"),
            // Never inside an escape: one that does not fit whole goes.
            ("ab\u{200b}cdef", 5, "ab…", "ab…"),
            ("ab\u{1b}cdef", 5, "ab…", "ab…"),
            ("ab\\cdef", 3, "ab…", "ab…"),
        ] {
            let got = truncate(name, room, Glyphs::Unicode);
            assert_eq!(got, cut, "{name:?}");
            assert_eq!(drawn(&got, false), shown, "{name:?}");
            assert!(columns(&got, false) <= room, "{name:?}");
        }
        // Under ASCII glyphs too, where the draw shows `?` for the rest.
        assert_eq!(truncate("写真フォルダ", 5, Glyphs::Ascii), "写真フォ~");
        assert_eq!(
            drawn(&truncate("写真フォルダ", 5, Glyphs::Ascii), true),
            "????~"
        );
    }
}

#[cfg(test)]
mod p5_sec_04 {
    use std::path::PathBuf;

    use duscope_core::interchange::import::{ImportFormat, import};
    use duscope_core::query::{ArenaView, SizeKind};
    use duscope_core::rollup::roll_up;
    use duscope_core::rules::{Class, Classes};

    use super::{Base, ColorBy, Glyphs, PaintOpts, dominant, paint_viewer};
    use crate::packs::Pack;
    use crate::pixels::Picture;

    /// The second guard: a class list shorter than the view (an id past its
    /// end comes only from a damaged index, which the view keeps inside it
    /// and the verb reports) reads as `other` wherever a tile looks a class
    /// up, where it was an index past the list's end, a panic.
    #[test]
    fn p5_sec_04_an_id_past_the_class_list_reads_as_other() {
        let json = r#"[1,2,{"progname":"ncdu"},[{"name":"/t"},{"name":"a.rs","asize":4096,"dsize":4096},[{"name":"d"},{"name":"b.zip","asize":8192,"dsize":8192}]]]"#;
        let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
            .unwrap()
            .arena;
        let rollup = roll_up(&mut arena);
        let view = ArenaView::new(&arena, &rollup, PathBuf::from("/t"));
        let (pack, classes) = (Pack::mocha(), Classes::vendored());
        let opts = PaintOpts {
            pack: &pack,
            color_by: ColorBy::Type,
            glyphs: Glyphs::Unicode,
            depth: None,
            min_tile: 1,
            pool_files: false,
            size: SizeKind::Allocated,
            now: 0,
            classes: &classes,
        };
        assert_eq!(
            dominant(&view, &[], SizeKind::Allocated, 0, false),
            Class::Other
        );
        let (_, drawn) = paint_viewer(&view, &opts, 40, 12, &[], Base::default());
        assert!(!drawn.is_empty());
        let picture = Picture::draw(&view, &opts, 20, 6, (8, 16), Some(&[]), Base::default());
        assert!(picture.is_ok());
    }
}

#[cfg(test)]
mod p5_map_01 {
    use std::borrow::Cow;
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};

    use duscope_core::arena::Arena;
    use duscope_core::interchange::import::{ImportFormat, import};
    use duscope_core::query::{ArenaView, Node, SizeKind, TreeView};
    use duscope_core::rollup::{RollUp, roll_up};
    use duscope_core::rules::Classes;
    use unicode_width::UnicodeWidthStr as _;

    use super::{
        Base, ColorBy, Glyphs, LsColors, PaintOpts, TINT, classes_of, compact, cut_name, paint,
        paint_viewer, truncate, truncate_start,
    };
    use crate::cells::{CellBuffer, Color, Depth};
    use crate::packs::{NAMES, Pack, alike};

    const MIB: u64 = 1 << 20;
    const DAY: i64 = 86_400;
    /// The tests' clock, in seconds.
    const NOW: i64 = 2_000_000_000;

    enum Item {
        File(String, u64, i64),
        Dir(String, Vec<Item>),
    }

    fn insert(items: &mut Vec<Item>, path: &str, bytes: u64, days: i64) {
        match path.split_once('/') {
            None => items.push(Item::File(path.to_owned(), bytes, days)),
            Some((dir, rest)) => {
                let at = items
                    .iter()
                    .position(|i| matches!(i, Item::Dir(name, _) if name == dir))
                    .unwrap_or_else(|| {
                        items.push(Item::Dir(dir.to_owned(), Vec::new()));
                        items.len() - 1
                    });
                if let Item::Dir(_, children) = &mut items[at] {
                    insert(children, rest, bytes, days);
                }
            }
        }
    }

    fn json(items: &[Item], out: &mut String) {
        for item in items {
            match item {
                Item::File(name, bytes, days) => {
                    let mtime = NOW - days * DAY;
                    let _ = write!(
                        out,
                        r#",{{"name":"{name}","asize":{bytes},"dsize":{bytes},"mtime":{mtime}}}"#
                    );
                }
                Item::Dir(name, children) => {
                    let _ = write!(out, r#",[{{"name":"{name}"}}"#);
                    json(children, out);
                    out.push(']');
                }
            }
        }
    }

    /// A scan of `/t` from an ncdu export: each file as its path, its
    /// bytes and its age in days, the folders as the paths need them.
    fn tree(files: &[(&str, u64, i64)]) -> (Arena, RollUp) {
        let mut items = Vec::new();
        for &(path, bytes, days) in files {
            insert(&mut items, path, bytes, days);
        }
        let mut text = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/t"}"#);
        json(&items, &mut text);
        text.push_str("]]");
        let mut arena = import(text.as_bytes(), Some(ImportFormat::Ncdu))
            .unwrap()
            .arena;
        let rollup = roll_up(&mut arena);
        (arena, rollup)
    }

    fn opts<'a>(
        pack: &'a Pack,
        classes: &'a Classes,
        color_by: ColorBy,
        pool_files: bool,
    ) -> PaintOpts<'a> {
        PaintOpts {
            pack,
            color_by,
            glyphs: Glyphs::Unicode,
            depth: None,
            min_tile: 1,
            pool_files,
            size: SizeKind::Apparent,
            now: NOW * 1_000_000_000,
            classes,
        }
    }

    /// Every colour `buffer` draws, foreground and background.
    fn colors(buffer: &CellBuffer) -> Vec<Color> {
        (0..buffer.height())
            .flat_map(|y| (0..buffer.width()).map(move |x| (x, y)))
            .filter_map(|(x, y)| buffer.get(x, y))
            .flat_map(|cell| [cell.fg, cell.bg])
            .collect()
    }

    const COLOR_BYS: [ColorBy; 4] = [ColorBy::Type, ColorBy::Folder, ColorBy::Level, ColorBy::Age];

    #[test]
    fn p5_map_01_no_fill_is_drawn_like_the_cursor_or_its_path() {
        // Twelve top-level folders of every class and age, one of them
        // eleven levels deep.
        let mut files: Vec<(String, u64, i64)> = Vec::new();
        let exts = ["rs", "mp4", "zip", "db", "so", "pdf", "xyz"];
        let ages = [0, 3, 10, 100, 1000];
        for (i, mib) in (0..12).zip((13..=24).rev()) {
            let (ext, days) = (exts[i % exts.len()], ages[i % ages.len()]);
            files.push((format!("d{i:02}/f.{ext}"), mib * MIB, days));
            files.push((format!("d{i:02}/g.{ext}"), mib / 2 * MIB, days + 2));
        }
        let mut deep = String::from("d00");
        for level in 1..=11 {
            let _ = write!(deep, "/c{level}");
            let ext = exts[level % exts.len()];
            let days = ages[level % ages.len()];
            files.push((format!("{deep}/x.{ext}"), 4 * MIB, days));
        }
        let files: Vec<(&str, u64, i64)> =
            files.iter().map(|(p, b, d)| (p.as_str(), *b, *d)).collect();
        let tree = tree(&files);
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/t"));
        let classes = Classes::vendored();
        let class_of = classes_of(&view, &classes);
        let by: Vec<ColorBy> = COLOR_BYS
            .into_iter()
            .chain([ColorBy::LsColors(LsColors::default())])
            .collect();
        for name in NAMES {
            let pack = Pack::named(name).unwrap();
            let (accent, link) = (pack.roles.accent, pack.roles.link);
            for color_by in &by {
                for pool_files in [false, true] {
                    let opts = opts(&pack, &classes, color_by.clone(), pool_files);
                    let map = paint(&view, &opts, 160, 50);
                    let (viewer, drawn) =
                        paint_viewer(&view, &opts, 160, 50, &class_of, Base::default());
                    assert!(drawn.len() > 30, "{name} {color_by:?}");
                    for color in colors(&map).into_iter().chain(colors(&viewer)) {
                        let case = format!("{name} {color_by:?} pool {pool_files}: {color:?}");
                        assert_eq!(alike(color, accent), None, "accent, {case}");
                        assert_eq!(alike(color, link), None, "link, {case}");
                    }
                }
            }
        }
    }

    #[test]
    fn p5_map_01_pooled_files_follow_color_by() {
        // Files with no suffix are `other`, a colour in no pack's cycle or
        // ramp.
        let tree = tree(&[
            ("a/f1", 8 * MIB, 2),
            ("a/f2", 4 * MIB, 100),
            ("a/s/g", 2 * MIB, 10),
            ("b/h", 6 * MIB, 400),
        ]);
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/t"));
        let classes = Classes::vendored();
        let mocha = Pack::mocha();
        let other = mocha.class(duscope_core::rules::Class::Other);
        let painted = |color_by: ColorBy| {
            let map = paint(&view, &opts(&mocha, &classes, color_by, true), 60, 20);
            let found = colors(&map);
            let text = map.to_ansi(Depth::None);
            let has = move |color: Color| {
                found.contains(&color) || found.contains(&color.mix(mocha.roles.base, TINT))
            };
            (has, text)
        };
        // By type, the files' class.
        let (has, text) = painted(ColorBy::Type);
        assert!(has(other));
        assert!(
            text.contains("2 files") && text.contains("1 file "),
            "{text}"
        );
        assert!(!text.contains("1 files"), "{text}");
        // By folder, a's files in a's colour, b's in b's.
        let (has, _) = painted(ColorBy::Folder);
        assert!(has(mocha.cycle[0]) && has(mocha.cycle[1]));
        assert!(!has(other));
        // By level, the files' depth, 2.
        let (has, _) = painted(ColorBy::Level);
        assert!(has(mocha.cycle[2]));
        assert!(!has(other));
        // By age, the newest file's: a's files are two days old (f2 alone
        // would be a hundred), b's four hundred.
        let (has, _) = painted(ColorBy::Age);
        assert!(has(mocha.age[1]) && has(mocha.age[4]));
        assert!(!has(mocha.age[3]) && !has(other));
    }

    /// A view whose files `x` and `y` are 2^63 bytes each, and their
    /// folders `u64::MAX`, as a walk of sparse files can make them (an
    /// import refuses such a tree).
    struct Huge<'a>(ArenaView<'a>);

    impl TreeView for Huge<'_> {
        fn len(&self) -> u32 {
            self.0.len()
        }

        fn node(&self, id: u32) -> Node {
            let mut node = self.0.node(id);
            let size = match self.0.name(id).as_ref() {
                b"x" | b"y" => 1 << 63,
                b"z" => MIB,
                _ => u64::MAX,
            };
            (node.apparent, node.allocated) = (size, size);
            node
        }

        fn root_path(&self) -> &Path {
            self.0.root_path()
        }

        fn full_attrs(&self) -> bool {
            self.0.full_attrs()
        }

        fn name(&self, id: u32) -> Cow<'_, [u8]> {
            self.0.name(id)
        }
    }

    #[test]
    fn p5_map_01_pooled_bytes_past_the_largest_size_saturate() {
        let tree = tree(&[("d/x", MIB, 1), ("d/y", MIB, 1), ("d/z", MIB, 1)]);
        let view = Huge(ArenaView::new(&tree.0, &tree.1, PathBuf::from("/t")));
        let classes = Classes::vendored();
        let mocha = Pack::mocha();
        for size in [SizeKind::Apparent, SizeKind::Allocated] {
            let opts = PaintOpts {
                size,
                ..opts(&mocha, &classes, ColorBy::Type, true)
            };
            let text = paint(&view, &opts, 60, 20).to_ansi(Depth::None);
            assert!(text.contains("3 files"), "{text}");
            assert!(text.contains("d · 16E"), "{text}");
        }
    }

    #[test]
    fn p5_map_01_sizes_carry_into_the_next_unit() {
        assert_eq!(compact(1023), "1023B");
        assert_eq!(compact(1_047_552), "1023K");
        // Rounds to 1024K: the next unit.
        assert_eq!(compact(1_048_575), "1.0M");
        assert_eq!(compact(1_048_576), "1.0M");
        assert_eq!(compact((1 << 50) - 1), "1.0P");
        assert_eq!(compact((1 << 60) - 1), "1.0E");
        assert_eq!(compact(u64::MAX), "16E");
    }

    #[test]
    fn p5_map_01_a_name_with_no_character_in_its_room_is_not_drawn() {
        assert_eq!(cut_name("Pictures", 1, Glyphs::Unicode), None);
        assert_eq!(cut_name("Pictures", 0, Glyphs::Unicode), None);
        assert_eq!(cut_name("\u{5199}\u{771f}", 2, Glyphs::Unicode), None);
        assert_eq!(cut_name("P", 1, Glyphs::Unicode).as_deref(), Some("P"));
        assert_eq!(
            cut_name("Pictures", 3, Glyphs::Ascii).as_deref(),
            Some("Pi~")
        );
        // A box seven columns wide has room for one: its outline alone,
        // where a one-letter name is shown whole.
        let classes = Classes::vendored();
        let mocha = Pack::mocha();
        for (name, top) in [("Pictures", "┌─────┐"), ("P", "┌─ P ─┐")] {
            let path = format!("{name}/a.jpg");
            let tree = tree(&[(&path, MIB, 1)]);
            let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/t"));
            let map = paint(&view, &opts(&mocha, &classes, ColorBy::Type, false), 7, 8);
            let text = map.to_ansi(Depth::None);
            assert_eq!(text.lines().next(), Some(top), "{text}");
        }
        // With shades a leaf five columns wide has room for the class
        // letter alone.
        let tree = tree(&[("photo.jpg", MIB, 1)]);
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/t"));
        let shades = Pack::named("no-color").unwrap();
        let map = paint(&view, &opts(&shades, &classes, ColorBy::Type, false), 5, 4);
        let text = map.to_ansi(Depth::None);
        assert!(text.contains("  m ") && !text.contains('…'), "{text}");
    }

    #[test]
    fn p5_map_01_a_cut_keeps_whole_glyphs_from_either_end() {
        // From the end: no accent is left to ride on the ellipsis.
        assert_eq!(
            truncate_start("ae\u{301}\u{5199}", 3, Glyphs::Unicode),
            "…\u{5199}"
        );
        assert_eq!(
            truncate_start("/srv/data/Cache.db", 10, Glyphs::Unicode),
            "…/Cache.db"
        );
        assert_eq!(
            truncate_start("/srv/data/Cache.db", 10, Glyphs::Ascii),
            "~/Cache.db"
        );
        assert_eq!(truncate_start("short", 10, Glyphs::Unicode), "short");
        assert_eq!(truncate_start("short", 0, Glyphs::Unicode), "");
        // From the front: a toned emoji is cut whole.
        assert_eq!(
            truncate("e\u{301}e\u{301}e\u{301}x", 3, Glyphs::Unicode),
            "e\u{301}e\u{301}…"
        );
        assert_eq!(
            truncate("\u{1f44d}\u{1f3fd}abc", 3, Glyphs::Unicode),
            "\u{1f44d}\u{1f3fd}…"
        );
    }

    #[test]
    fn p5_map_01_a_row_with_emoji_names_keeps_its_width() {
        let tree = tree(&[
            ("\u{2764}\u{fe0f} love letters/a.txt", 5 * MIB, 1),
            ("\u{2600}\u{fe0f} summer/b.jpg", 4 * MIB, 1),
            ("\u{1f44d}\u{1f3fd} thumbs/c.jpg", 4 * MIB, 1),
            (
                "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} family/d.jpg",
                4 * MIB,
                1,
            ),
            ("plain/e.txt", 3 * MIB, 1),
            ("\u{2764}\u{fe0f}.txt", 3 * MIB, 1),
        ]);
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/t"));
        let classes = Classes::vendored();
        let mocha = Pack::mocha();
        for (w, h) in [(80, 20), (120, 30)] {
            let map = paint(&view, &opts(&mocha, &classes, ColorBy::Type, false), w, h);
            let text = map.to_ansi(Depth::None);
            for line in text.lines() {
                assert_eq!(line.width(), usize::from(w), "{line:?}");
            }
            assert!(text.contains("\u{2764} love"), "{text}");
            assert!(!text.contains('\u{fe0f}'), "{text}");
        }
    }
}
