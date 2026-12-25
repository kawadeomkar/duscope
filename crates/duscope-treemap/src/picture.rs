//! `render`'s picture of the treemap, at any size in pixels: the layout
//! walked once and drawn on a `Canvas`, the SVG writer's
//! ([`crate::svg`]) or the PNG rasteriser's ([`crate::png`]).
//!
//! - **Layout:** the static map's tiles, in pixels: a directory's children
//!   squarified ([`Algorithm::Squarify`]), or with [`Algorithm::Gp`] its
//!   files first cut from its subfolders (the files on the right or at the
//!   bottom) and each half laid out by the balanced tree, as
//!   `GrandPerspective` lays out a folder; a half that weighs nothing is
//!   laid out with the rest. Directories open down to `--depth`, while
//!   their tile is at least 2 px each way and something is under them; as
//!   in `GrandPerspective`, directories are not outlined and only leaves
//!   are painted. What lays out below a pixel is pooled into `+N small`.
//! - **Shading** (`GradientRectangleDrawer.m`): each colour's 256-step
//!   table (`shade`), lightest at a tile's top-left corner and darkest
//!   along its bottom and right edges, with L-shaped contours; tiles under
//!   3 px each way are flat.
//! - **Labels:** a cell is 0.6 em wide and 1.3 em tall at a font size of
//!   the picture's smaller side over 50 (10 to 16 px); a leaf at least 5
//!   cells wide and 1 tall shows its name, one at least 8 by 2 its size
//!   below, cut with `…`, in the static map's label colour for the fill
//!   behind it, clipped to its tile. Control characters show as escapes.
//!   The labels are drawn once every tile is.
//! - **Under the map**, where the picture is at least 40 by 12 cells: the
//!   legend (each class's share) and the totals.
//! - **The viewer's picture** (`--treemap pixels`,
//!   [`crate::pixels::Picture`]) may be of a folder the viewer zooms to:
//!   its tiles keep the whole map's colours, as the cell map's do
//!   ([`Base`]), and the tiles drawn are noted, so that the viewer can mark
//!   its cursor on them.

use std::borrow::Cow;
use std::io;

use duscope_core::query::{Node, TreeView, children};
use duscope_core::rules::Class;

use crate::cells::Color;
use crate::gp::cut;
use crate::paint::{
    Base, Dominant, Drawn, DrawnKind, Glyphs, PaintOpts, classes_of, compact, dominant, readable,
    rgb, tile_color, truncate,
};
use crate::width::glyphs;
use crate::{Algorithm, Rect, layout};

/// The largest picture, in pixels each way.
pub const MAX_SIDE: u16 = 16_384;

/// A colour's red, green and blue.
pub(crate) type Rgb = (u8, u8, u8);

/// How the picture is drawn.
#[derive(Debug, Clone)]
pub struct PictureOpts<'a> {
    /// The map's colours, `--color-by`, `--depth`, `--pool-files`, the
    /// size the tiles weigh and the classes table.
    pub paint: PaintOpts<'a>,
    /// `--layout`.
    pub algorithm: Algorithm,
    /// The picture's width, in pixels (at most [`MAX_SIDE`]).
    pub width: u16,
    /// Its height.
    pub height: u16,
    /// The picture's title: the tree's path.
    pub title: String,
    /// Each class's share of the scan, largest first, for the legend.
    pub legend: Vec<(Class, f64)>,
    /// The totals line.
    pub summary: String,
}

/// What a picture is drawn on.
pub(crate) trait Canvas {
    /// A leaf filling `rect`, shaded in `rgb` (flat under 3 px each way).
    fn tile(&mut self, rect: Rect, rgb: Rgb) -> io::Result<()>;
    /// `lines`, the first at `baseline` from `left` and each next one
    /// `step` lower, in `ink`, clipped to `clip`.
    fn label(
        &mut self,
        clip: Rect,
        left: u32,
        baseline: u32,
        step: u32,
        lines: &[String],
        ink: Rgb,
    ) -> io::Result<()>;
    /// A square of `side` pixels at `x`, `y`, in `rgb`.
    fn swatch(&mut self, x: u32, y: u32, side: u32, rgb: Rgb) -> io::Result<()>;
    /// `text` from `left` at `baseline`, in `ink`.
    fn text(&mut self, left: u32, baseline: u32, text: &str, ink: Rgb) -> io::Result<()>;
}

/// The picture's sizes, in pixels.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Metrics {
    pub width: u16,
    pub height: u16,
    /// The font size.
    pub font: u32,
    /// A cell: 0.6 em wide, 1.3 em tall.
    pub cell_w: u32,
    pub cell_h: u32,
    /// The map's height: the picture's, less the band under it.
    pub map_h: u16,
    /// Whether the legend and the totals fit under the map.
    pub footer: bool,
}

impl Metrics {
    pub(crate) fn of(opts: &PictureOpts<'_>) -> Metrics {
        let width = opts.width.clamp(1, MAX_SIDE);
        let height = opts.height.clamp(1, MAX_SIDE);
        let font = u32::from(width.min(height) / 50).clamp(10, 16);
        let cell_w = (font * 3).div_ceil(5);
        let cell_h = (font * 13).div_ceil(10);
        let footer = u32::from(width) >= 40 * cell_w && u32::from(height) >= 12 * cell_h;
        let band = if footer { cell_h * 5 / 2 } else { 0 };
        Metrics {
            width,
            height,
            font,
            cell_w,
            cell_h,
            map_h: u16::try_from(u32::from(height) - band).unwrap_or(height),
            footer,
        }
    }
}

/// What a picture of part of a scan carries beside its options: the
/// viewer's, of the folder it zooms to.
#[derive(Clone, Copy, Default)]
pub(crate) struct Within<'c> {
    /// Where the picture's root stands in the scan, so that its tiles keep
    /// the whole map's `--color-by folder` and `level` colours.
    pub base: Base,
    /// Each of the picture's entries' class, by id, worked out already;
    /// `None` works them out.
    pub class_of: Option<&'c [Class]>,
    /// A folder's dominant classes, by the picture's ids, where the viewer
    /// worked them out already; `None` walks each folder drawn as one tile.
    pub dominant: Option<&'c dyn Fn(u32) -> Option<Dominant>>,
    /// Whether the tiles drawn are noted.
    pub note: bool,
}

impl std::fmt::Debug for Within<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Within")
            .field("base", &self.base)
            .field("class_of", &self.class_of.map(<[Class]>::len))
            .field("dominant", &self.dominant.is_some())
            .field("note", &self.note)
            .finish()
    }
}

/// What [`draw`] drew.
#[derive(Debug, Default)]
pub(crate) struct Drawing {
    /// The number of tiles painted.
    pub tiles: u64,
    /// With [`Within::note`], the tiles laid out, in pixels: each entry's
    /// own (a folder whose children are laid out inside it as
    /// [`DrawnKind::Box`], with no outline), each folder's pool and files.
    pub drawn: Vec<Drawn>,
}

/// A label, drawn once the tiles are.
struct Label {
    clip: Rect,
    left: u32,
    baseline: u32,
    lines: Vec<String>,
    ink: Rgb,
}

/// Draws the picture of the scan in `view` on `canvas`: the tiles, their
/// labels, then the legend and the totals; `within` says where `view`
/// stands in the scan.
pub(crate) fn draw(
    view: &dyn TreeView,
    opts: &PictureOpts<'_>,
    metrics: Metrics,
    canvas: &mut dyn Canvas,
    within: &Within<'_>,
) -> io::Result<Drawing> {
    let base = within.base;
    let mut walk = Walk {
        view,
        opts,
        metrics,
        canvas,
        class_of: within.class_of.map_or_else(
            || Cow::Owned(classes_of(view, opts.paint.classes)),
            Cow::Borrowed,
        ),
        known: within.dominant,
        base,
        labels: Vec::new(),
        tiles: 0,
        drawn: within.note.then(Vec::new),
    };
    if !view.is_empty() {
        let root = view.node(0);
        let area = Rect::new(0, 0, metrics.width, metrics.map_h);
        // Below the scan's root every tile is inside one top-level folder.
        let folder = base.folder.filter(|_| base.depth > 0);
        if root.is_dir() {
            walk.block(&root, area, 0, folder)?;
        } else {
            let class = walk.class_of.first().copied().unwrap_or(Class::Other);
            let color = tile_color(view, &opts.paint, &root, class, base.depth, folder);
            walk.leaf(
                area,
                color,
                &name_of(view, &root),
                Some(root.size(opts.paint.size)),
            )?;
        }
    }
    let Walk {
        canvas,
        labels,
        tiles,
        drawn,
        ..
    } = walk;
    for label in &labels {
        canvas.label(
            label.clip,
            label.left,
            label.baseline,
            metrics.cell_h,
            &label.lines,
            label.ink,
        )?;
    }
    if metrics.footer {
        under(canvas, opts, metrics)?;
    }
    Ok(Drawing {
        tiles,
        drawn: drawn.unwrap_or_default(),
    })
}

/// The walk's state.
struct Walk<'v, 'o, 'c> {
    view: &'v dyn TreeView,
    opts: &'o PictureOpts<'o>,
    metrics: Metrics,
    canvas: &'c mut dyn Canvas,
    /// Each entry's class, by pre-order id.
    class_of: Cow<'o, [Class]>,
    /// The folders' dominant classes the viewer worked out, where it did.
    known: Option<&'o dyn Fn(u32) -> Option<Dominant>>,
    /// Where the picture's root stands in the scan.
    base: Base,
    labels: Vec<Label>,
    tiles: u64,
    /// The tiles laid out, when they are noted.
    drawn: Option<Vec<Drawn>>,
}

/// A tile to place: an entry, or a directory's files under `--pool-files`.
#[derive(Debug, Clone, Copy)]
enum Item {
    Entry(u32),
    /// The directory's id, its file count.
    Files(u32, u64),
}

/// A tile laid out and not yet painted, on the stack of tiles
/// [`Walk::block`] keeps.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// Entry `id`'s tile in folder `parent`'s block: a folder opens in it,
    /// anything else is one leaf; `folder` is the rank of the top-level
    /// folder above.
    Entry {
        id: u32,
        parent: u32,
        rect: Rect,
        folder: Option<usize>,
    },
    /// Folder `dir`'s `count` files as one tile, under `--pool-files`.
    Files { dir: u32, count: u64, rect: Rect },
    /// Folder `dir`'s `+N small` tile, of `count` children.
    Small { dir: u32, count: usize, rect: Rect },
}

impl Walk<'_, '_, '_> {
    /// The class holding most of the bytes under directory `id`, only its
    /// own files' with `own_files`: the viewer's, where it worked it out.
    fn dominant(&self, id: u32, own_files: bool) -> Class {
        match self.known.and_then(|known| known(id)) {
            Some(found) if own_files => found.own,
            Some(found) => found.tree,
            None => dominant(
                self.view,
                &self.class_of,
                self.opts.paint.size,
                id,
                own_files,
            ),
        }
    }

    /// Lays out `dir`'s children in `area` and paints each, a folder that
    /// opens by laying out its own children in its tile, before the tile
    /// after it; `depth` is `dir`'s, `folder` the rank of the top-level
    /// folder above.
    ///
    /// The tiles laid out and not yet painted wait on a stack of the walk's
    /// own, the next on top, not on the call stack: a folder that is its
    /// parent's only child gets its parent's whole tile, so a chain of
    /// folders opens down to its last, however deep the tree.
    fn block(
        &mut self,
        dir: &Node,
        area: Rect,
        depth: u32,
        folder: Option<usize>,
    ) -> io::Result<()> {
        let mut steps = Vec::new();
        self.open(dir, area, depth, folder, &mut steps);
        let opts = self.opts;
        let paint = &opts.paint;
        while let Some(step) = steps.pop() {
            match step {
                Step::Entry {
                    id,
                    parent,
                    rect,
                    folder,
                } => {
                    let node = self.view.node(id);
                    // A directory with nothing under it (empty, or unread)
                    // is a leaf, whatever it weighs.
                    let open = paint.depth.is_none_or(|cap| node.depth < cap.max(1))
                        && node.last_id > node.id;
                    if node.is_dir() && open && rect.w >= 2 && rect.h >= 2 {
                        self.note(id, parent, rect, DrawnKind::Box { open: true });
                        self.open(&node, rect, node.depth, folder, &mut steps);
                    } else {
                        self.note(id, parent, rect, DrawnKind::Leaf);
                        // `get`: the view keeps every id below its length,
                        // and a class past it would be a damaged index's,
                        // which the verb reports.
                        let class = if node.is_dir() {
                            self.dominant(id, false)
                        } else {
                            self.class_of
                                .get(id as usize)
                                .copied()
                                .unwrap_or(Class::Other)
                        };
                        let depth = node.depth + self.base.depth;
                        let color = tile_color(self.view, paint, &node, class, depth, folder);
                        let name = name_of(self.view, &node);
                        self.leaf(rect, color, &name, Some(node.size(paint.size)))?;
                    }
                }
                Step::Files { dir, count, rect } => {
                    self.note(dir, dir, rect, DrawnKind::Files);
                    let class = self.dominant(dir, true);
                    let color = paint.pack.class(class);
                    self.leaf(rect, color, &format!("{count} files"), None)?;
                }
                Step::Small { dir, count, rect } => {
                    self.note(dir, dir, rect, DrawnKind::Small);
                    let color = paint.pack.class(Class::Other);
                    self.leaf(rect, color, &format!("+{count} small"), None)?;
                }
            }
        }
        Ok(())
    }

    /// Lays out `dir`'s children in `area` and puts their tiles on `steps`,
    /// the first on top; `depth` is `dir`'s, `folder` the rank of the
    /// top-level folder above.
    fn open(
        &self,
        dir: &Node,
        area: Rect,
        depth: u32,
        folder: Option<usize>,
        steps: &mut Vec<Step>,
    ) {
        let size = self.opts.paint.size;
        let mut files: Vec<(Item, u64)> = Vec::new();
        let mut dirs: Vec<(Item, u64)> = Vec::new();
        let mut pooled = (0u64, 0u64);
        for id in children(self.view, dir) {
            let node = self.view.node(id);
            let weight = node.counted(size);
            if node.is_dir() {
                dirs.push((Item::Entry(id), weight));
            } else if self.opts.paint.pool_files {
                pooled.0 += weight;
                pooled.1 += 1;
            } else {
                files.push((Item::Entry(id), weight));
            }
        }
        if pooled.1 > 0 {
            files.push((Item::Files(dir.id, pooled.1), pooled.0));
        }
        // A top-level folder's rank among the root's children, largest
        // first, as the static map numbers them; a zoomed picture's root is
        // inside one already.
        let ranks: Vec<usize> = if depth == 0 && self.base.depth == 0 {
            let mut all: Vec<(u64, usize)> = files
                .iter()
                .chain(&dirs)
                .enumerate()
                .map(|(i, &(_, w))| (w, i))
                .collect();
            all.sort_by(|a, b| b.0.cmp(&a.0));
            let mut ranks = vec![0; all.len()];
            for (rank, &(_, i)) in all.iter().enumerate() {
                ranks[i] = rank;
            }
            ranks
        } else {
            Vec::new()
        };
        let rank = |i: usize| folder.or_else(|| ranks.get(i).copied());
        let files_n = files.len();
        let file_weight: u64 = files.iter().map(|&(_, w)| w).sum();
        let dir_weight: u64 = dirs.iter().map(|&(_, w)| w).sum();
        // The tiles in the order they are painted, then turned over so that
        // the first is on top.
        let first = steps.len();
        // A half that weighs nothing is not cut off: laid out with the
        // rest, its entries go to the pool.
        if self.opts.algorithm == Algorithm::Gp && file_weight > 0 && dir_weight > 0 {
            let whole = u128::from(file_weight) + u128::from(dir_weight);
            let (files_area, dirs_area) = cut(area, u128::from(file_weight), whole);
            self.lay(dir.id, &files, files_area, &|i| rank(i), steps);
            self.lay(dir.id, &dirs, dirs_area, &|i| rank(files_n + i), steps);
        } else {
            let all: Vec<(Item, u64)> = files.into_iter().chain(dirs).collect();
            self.lay(dir.id, &all, area, &rank, steps);
        }
        steps[first..].reverse();
    }

    /// Lays `items`, children of directory `dir`, out in `area` with the
    /// algorithm asked for, and adds their tiles to `laid` in order, then
    /// the pool's; `folder` gives an item's top-level folder.
    fn lay(
        &self,
        dir: u32,
        items: &[(Item, u64)],
        area: Rect,
        folder: &dyn Fn(usize) -> Option<usize>,
        laid: &mut Vec<Step>,
    ) {
        if items.is_empty() || area.w == 0 || area.h == 0 {
            return;
        }
        let weights: Vec<(u64, usize)> = items
            .iter()
            .enumerate()
            .map(|(i, &(_, w))| (w, i))
            .collect();
        let layout = layout(&weights, area, self.opts.algorithm, 1);
        for tile in &layout.tiles {
            laid.push(match items[tile.id].0 {
                Item::Entry(id) => Step::Entry {
                    id,
                    parent: dir,
                    rect: tile.rect,
                    folder: folder(tile.id),
                },
                Item::Files(dir, count) => Step::Files {
                    dir,
                    count,
                    rect: tile.rect,
                },
            });
        }
        if let Some(small) = &layout.small {
            laid.push(Step::Small {
                dir,
                count: small.ids.len(),
                rect: small.rect,
            });
        }
    }

    /// Notes a tile laid out, when the tiles are noted: `id`'s own, or
    /// for a pool or the files' tile, its folder's; `parent` the folder
    /// whose block holds it.
    fn note(&mut self, id: u32, parent: u32, rect: Rect, kind: DrawnKind) {
        if let Some(drawn) = &mut self.drawn
            && rect.w > 0
            && rect.h > 0
        {
            drawn.push(Drawn {
                id,
                parent,
                rect,
                kind,
            });
        }
    }

    /// Paints one leaf in `rect`, shaded in `color`, and queues its label.
    fn leaf(&mut self, rect: Rect, color: Color, name: &str, size: Option<u64>) -> io::Result<()> {
        if rect.w == 0 || rect.h == 0 {
            return Ok(());
        }
        self.tiles += 1;
        let rgb = rgb(color).unwrap_or((128, 128, 128));
        self.canvas.tile(rect, rgb)?;
        self.label(rect, rgb, name, size);
        Ok(())
    }

    /// Queues `rect`'s label: the name at 5 cells by 1 and more, the size
    /// below it at 8 by 2.
    fn label(&mut self, rect: Rect, rgb: Rgb, name: &str, size: Option<u64>) {
        let Metrics {
            font,
            cell_w,
            cell_h,
            ..
        } = self.metrics;
        let (width, height) = (u32::from(rect.w), u32::from(rect.h));
        if width < 5 * cell_w || height < cell_h {
            return;
        }
        // The label sits where the gradient is light, near the top left.
        let light = shade(rgb, 200);
        let ink = rgb_of(readable(
            Color::Rgb(light.0, light.1, light.2),
            self.opts.paint.pack,
        ));
        let room = usize::try_from(width / cell_w)
            .unwrap_or(0)
            .saturating_sub(3);
        let mut lines = vec![shown(&truncate(name, room, Glyphs::Unicode))];
        if let Some(size) = size
            && width >= 8 * cell_w
            && height >= 2 * cell_h
        {
            lines.push(compact(size));
        }
        self.labels.push(Label {
            clip: rect,
            left: u32::from(rect.x) + cell_w,
            baseline: u32::from(rect.y) + cell_h.midpoint(font),
            lines,
            ink,
        });
    }
}

/// An entry's label: its name, a directory's with a `/`.
fn name_of(view: &dyn TreeView, node: &Node) -> String {
    let mut name = String::from_utf8_lossy(&view.name(node.id)).into_owned();
    if node.is_dir() && !name.ends_with('/') {
        name.push('/');
    }
    name
}

/// The legend and the totals, in the band under the map.
fn under(canvas: &mut dyn Canvas, opts: &PictureOpts<'_>, metrics: Metrics) -> io::Result<()> {
    let Metrics {
        font,
        cell_w,
        cell_h,
        map_h,
        ..
    } = metrics;
    let pack = opts.paint.pack;
    let text = rgb_of(pack.roles.text);
    let width = u32::from(metrics.width);
    let top = u32::from(map_h) + cell_h / 4;
    let baseline = top + cell_h.midpoint(font);
    let mut x = cell_w;
    for &(class, pct) in &opts.legend {
        let label = format!("{} {pct:.0}%", class.as_str());
        let needed = (u32::try_from(label.chars().count()).unwrap_or(0) + 4) * cell_w;
        if x + needed > width {
            break;
        }
        let side = font * 3 / 4;
        canvas.swatch(x, baseline - side, side, rgb_of(pack.class(class)))?;
        canvas.text(x + side + cell_w / 2, baseline, &label, text)?;
        x += needed;
    }
    let room = usize::try_from(width / cell_w)
        .unwrap_or(0)
        .saturating_sub(2);
    canvas.text(
        cell_w,
        baseline + cell_h,
        &shown(&truncate(&opts.summary, room, Glyphs::Unicode)),
        text,
    )
}

/// A colour's red, green and blue; grey for the terminal's own colour,
/// which a picture has not.
pub(crate) fn rgb_of(color: Color) -> Rgb {
    rgb(color).unwrap_or((128, 128, 128))
}

/// Step `index` (0 darkest to 255 lightest, 128 the colour itself) of
/// `GrandPerspective`'s gradient table for `rgb`, with its default gradient
/// of 0.5: darker below 128 by up to half the brightness; lighter above,
/// the brightness raised first and then the saturation lowered.
pub(crate) fn shade(rgb: Rgb, index: u32) -> Rgb {
    const GRADIENT: f64 = 0.5;
    let (hue, saturation, brightness) = hsb(rgb);
    let index = f64::from(index.min(255));
    let (saturation, brightness) = if index < 128.0 {
        (
            saturation,
            brightness * (1.0 - GRADIENT * (128.0 - index) / 128.0),
        )
    } else {
        let lifted = brightness + GRADIENT * (index - 128.0) / 128.0;
        if lifted > 1.0 {
            ((saturation - (lifted - 1.0)).max(0.0), 1.0)
        } else {
            (saturation, lifted)
        }
    };
    from_hsb(hue, saturation, brightness)
}

/// Hue (0 to 6), saturation and brightness (0 to 1).
fn hsb((red, green, blue): Rgb) -> (f64, f64, f64) {
    // The channels compared as bytes, exactly; the arithmetic in floats.
    let (top, bottom) = (red.max(green).max(blue), red.min(green).min(blue));
    let unit = |channel: u8| f64::from(channel) / 255.0;
    let (max, delta) = (unit(top), unit(top) - unit(bottom));
    let hue = if top == bottom {
        0.0
    } else if top == red {
        ((unit(green) - unit(blue)) / delta).rem_euclid(6.0)
    } else if top == green {
        (unit(blue) - unit(red)) / delta + 2.0
    } else {
        (unit(red) - unit(green)) / delta + 4.0
    };
    let saturation = if top == 0 { 0.0 } else { delta / max };
    (hue, saturation, max)
}

fn from_hsb(hue: f64, saturation: f64, brightness: f64) -> Rgb {
    let chroma = brightness * saturation;
    let middle = chroma * (1.0 - (hue.rem_euclid(2.0) - 1.0).abs());
    let (red, green, blue) = match hue {
        sector if sector < 1.0 => (chroma, middle, 0.0),
        sector if sector < 2.0 => (middle, chroma, 0.0),
        sector if sector < 3.0 => (0.0, chroma, middle),
        sector if sector < 4.0 => (0.0, middle, chroma),
        sector if sector < 5.0 => (middle, 0.0, chroma),
        _ => (chroma, 0.0, middle),
    };
    let floor = brightness - chroma;
    let byte = |value: f64| {
        let value = ((value + floor) * 255.0).round().clamp(0.0, 255.0);
        // In range after the clamp.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let value = value as u8;
        value
    };
    (byte(red), byte(green), byte(blue))
}

/// `text` as the picture shows it: control characters, separators,
/// bidirectional controls and zero-width characters as escapes (`\x1b`,
/// `\x200b`), and a backslash as `\\`, as the command line shows them to
/// people.
pub(crate) fn shown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for glyph in glyphs(text, false) {
        out.push(glyph.ch);
        out.extend(glyph.marks.iter().filter(|&&m| m != '\0'));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{shade, shown};

    #[test]
    fn p2_map_01_the_gradient_darkens_below_128_and_lightens_above() {
        let coffee = (0x99, 0x33, 0x00);
        assert_eq!(shade(coffee, 128), coffee);
        // Half the brightness at the darkest step.
        let dark = shade(coffee, 0);
        assert_eq!(dark, (0x4d, 0x1a, 0x00));
        // Brighter first, then paler, at the lightest.
        let light = shade(coffee, 255);
        assert!(
            light.0 == 0xff && light.1 > coffee.1 && light.2 > coffee.2,
            "{light:?}"
        );
        // Grey stays grey.
        let grey = shade((100, 100, 100), 0);
        assert!(grey.0 == grey.1 && grey.1 == grey.2);
    }

    #[test]
    fn p2_map_01_names_show_control_characters_as_escapes() {
        assert_eq!(shown("a\u{1b}b"), "a\\x1bb");
    }

    #[test]
    fn p5_cli_13_names_show_bidi_zero_width_and_separators_as_escapes() {
        assert_eq!(
            shown("a\u{9b}\u{7f}\u{202e}b\u{200b}c\u{200d}\u{2060}\u{feff}\u{2028}\u{2066}d"),
            "a\\x9b\\x7f\\x202eb\\x200bc\\x200d\\x2060\\xfeff\\x2028\\x2066d"
        );
        // A zero-width character first, which a mark would have nothing to
        // ride on.
        assert_eq!(shown("\u{200b}x"), "\\x200bx");
        // A combining accent still rides on its letter.
        assert_eq!(shown("e\u{301}"), "e\u{301}");
        // A backslash shows doubled, so a name cannot pass for an escape.
        assert_eq!(shown("a\\x1b\u{1b}"), "a\\\\x1b\\x1b");
    }

    /// The text of each `<text>` of the SVG of files named `files` (as JSON
    /// writes a name, each of `size` bytes) under `/t`, the picture
    /// 1200×600, with `summary` under the map.
    fn svg_texts(files: &[(&str, u32)], summary: &str) -> Vec<String> {
        use std::fmt::Write as _;
        use std::path::PathBuf;

        use duscope_core::interchange::import::{ImportFormat, import};
        use duscope_core::query::{ArenaView, SizeKind};
        use duscope_core::rollup::roll_up;
        use duscope_core::rules::{Class, Classes};

        use super::PictureOpts;
        use crate::Algorithm;
        use crate::packs::Pack;
        use crate::paint::{ColorBy, Glyphs, PaintOpts};
        use crate::svg::write_svg;

        let mut json = String::from(
            r#"[1,2,{"progname":"ncdu","timestamp":2114380800},[{"name":"/t","asize":0,"dsize":0}"#,
        );
        for (name, size) in files {
            let _ = write!(
                json,
                r#",{{"name":"{name}","asize":{size},"dsize":{size}}}"#
            );
        }
        json.push_str("]]");
        let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
            .unwrap()
            .arena;
        let rollup = roll_up(&mut arena);
        let view = ArenaView::new(&arena, &rollup, PathBuf::from("/t"));
        let (pack, classes) = (Pack::mocha(), Classes::vendored());
        let opts = PictureOpts {
            paint: PaintOpts {
                pack: &pack,
                color_by: ColorBy::Type,
                glyphs: Glyphs::Unicode,
                depth: None,
                min_tile: 1,
                pool_files: false,
                size: SizeKind::Apparent,
                now: 0,
                classes: &classes,
            },
            algorithm: Algorithm::Squarify,
            width: 1200,
            height: 600,
            title: "/t".to_owned(),
            legend: vec![(Class::Other, 100.0)],
            summary: summary.to_owned(),
        };
        let mut svg = Vec::new();
        write_svg(&view, &opts, &mut svg).unwrap();
        let svg = String::from_utf8(svg).unwrap();
        svg.split("<text ")
            .skip(1)
            .map(|part| {
                let text = &part[part.find('>').unwrap() + 1..];
                text[..text.find("</text>").unwrap()].to_owned()
            })
            .collect()
    }

    #[test]
    fn p5_cli_13_a_cut_label_and_the_summary_show_their_escapes_once() {
        // Three files whose long names hold ESC, the text `\x1b` and a
        // zero-width space near their start, as JSON writes them.
        let tail = "x".repeat(100);
        let names = [
            format!(r"c0-\u001b[31mRED-{tail}"),
            format!(r"bs-\\x1b-{tail}"),
            format!(r"zw-a\u200bb-{tail}"),
        ];
        let files = [
            (names[0].as_str(), 4_000_000),
            (names[1].as_str(), 3_500_000),
            (names[2].as_str(), 3_000_000),
        ];
        let summary = format!("sum-\u{1b}-\\x1b-\u{200b}-{}", "y".repeat(400));
        let texts = svg_texts(&files, &summary).join("\n");
        for once in [
            r"c0-\x1b[31mRED-x",
            r"bs-\\x1b-x",
            r"zw-a\x200bb-x",
            r"sum-\x1b-\\x1b-\x200b-y",
        ] {
            assert!(texts.contains(once), "no {once:?} in:\n{texts}");
        }
        for twice in [r"\\x1b[", r"\\\\x1b", r"\\x200b"] {
            assert!(!texts.contains(twice), "{twice:?} in:\n{texts}");
        }
        // Each cut after its own characters, then an ellipsis.
        assert!(texts.contains("x…\n"), "{texts}");
        assert!(texts.ends_with("y…"), "{texts}");
    }

    #[test]
    fn p5_cli_13_a_label_and_the_summary_are_cut_by_the_columns_their_escapes_take() {
        // Two files of one size, so their tiles are as wide: one named with
        // letters, which shows the label's room, and one with zero-width
        // spaces, each drawn as the six columns of `\x200b`. The second
        // shows as many whole escapes as fit in that room, never part of one.
        let letters = "y".repeat(150);
        let hidden = r"\u200b".repeat(150);
        let texts = svg_texts(
            &[(letters.as_str(), 1_000_000), (hidden.as_str(), 1_000_000)],
            "",
        );
        let room = texts.iter().find(|t| t.starts_with('y')).unwrap();
        let shown = texts.iter().find(|t| t.starts_with('\\')).unwrap();
        let fit = room.chars().count() - 1;
        assert_eq!(*shown, format!("{}…", r"\x200b".repeat(fit / 6)), "{room}");
        // The summary under the map, the same way.
        let room = svg_texts(&[(letters.as_str(), 1)], &"y".repeat(400));
        let shown = svg_texts(&[(letters.as_str(), 1)], &"\u{200b}".repeat(400));
        let (room, shown) = (room.last().unwrap(), shown.last().unwrap());
        let fit = room.chars().count() - 1;
        assert_eq!(*shown, format!("{}…", r"\x200b".repeat(fit / 6)), "{room}");
    }
}

#[cfg(test)]
mod p5_sec_21;
