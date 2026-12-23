//! P5-SEC-21: the picture's walk keeps the tiles still to paint on a stack
//! of its own. A chain of folders as deep as a scan saves is drawn, in
//! `render`'s SVG and PNG and in the viewer's picture, on a thread whose
//! stack the recursive walk it replaces overflows within a few hundred
//! levels; and on random trees the walk paints what that recursive walk
//! painted, call for call, which [`Walk::reference_block`] keeps here.

use std::borrow::Cow;
use std::fmt::Write as _;
use std::io;
use std::path::PathBuf;
use std::thread;

use duscope_core::interchange::import::{ImportFormat, import};
use duscope_core::query::{ArenaView, Node, SizeKind, TreeView, children};
use duscope_core::rollup::roll_up;
use duscope_core::rules::{Class, Classes};
use proptest::prelude::*;

use super::{Canvas, Item, Metrics, PictureOpts, Rgb, Walk, Within, name_of};
use crate::gp::cut;
use crate::packs::Pack;
use crate::paint::{
    Base, ColorBy, Dominant, Drawn, DrawnKind, Glyphs, PaintOpts, classes_of, tile_color,
};
use crate::pixels::Picture;
use crate::png::write_png;
use crate::svg::write_svg;
use crate::{Algorithm, Rect, layout};

/// The stack of the thread that draws the deep chain: about 270 levels of
/// the recursive walk's frames in a debug build (3.8 KiB a level), 1,100 in
/// a release build; the walk without recursion needs no more for 20,000.
const STACK: usize = 1 << 20;

/// An ncdu export of a chain of `depth` folders `d` under `/deep`, a file
/// of 1 MB at its bottom: the shape a scan saves of a chain made by
/// `mkdir` and `chdir` in a loop.
fn chain(depth: usize) -> String {
    let mut json = String::from(r#"[1,2,{"progname":"ncdu","timestamp":2114380800},"#);
    json.push_str(r#"[{"name":"/deep","asize":0,"dsize":0}"#);
    for _ in 0..depth {
        json.push_str(r#",[{"name":"d","asize":0,"dsize":0}"#);
    }
    json.push_str(r#",{"name":"leaf.bin","asize":1000000,"dsize":1000000}"#);
    json.push_str(&"]".repeat(depth));
    json.push_str("]]");
    json
}

fn paint_opts<'a>(pack: &'a Pack, classes: &'a Classes) -> PaintOpts<'a> {
    PaintOpts {
        pack,
        color_by: ColorBy::Type,
        glyphs: Glyphs::Unicode,
        depth: None,
        min_tile: 1,
        pool_files: false,
        size: SizeKind::Allocated,
        now: 0,
        classes,
    }
}

#[test]
fn p5_sec_21_a_deep_chain_is_drawn_without_the_call_stack() {
    const DEPTH: usize = 20_000;
    let mut arena = import(chain(DEPTH).as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/deep"));
    let (pack, classes) = (Pack::mocha(), Classes::vendored());
    let paint = paint_opts(&pack, &classes);
    thread::scope(|scope| {
        let drawn = thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(scope, || {
                for algorithm in [Algorithm::Squarify, Algorithm::Gp] {
                    let opts = PictureOpts {
                        paint: paint.clone(),
                        algorithm,
                        width: 320,
                        height: 200,
                        title: "/deep".to_owned(),
                        legend: vec![(Class::Other, 100.0)],
                        summary: String::new(),
                    };
                    // `render`'s pictures: the chain is one tile, the file
                    // at its bottom, from the root down.
                    let mut svg = Vec::new();
                    assert_eq!(write_svg(&view, &opts, &mut svg).unwrap(), 1);
                    let svg = String::from_utf8(svg).unwrap();
                    assert!(svg.contains(">leaf.bin</text>"), "{algorithm:?}");
                    assert!(svg.ends_with("</svg>\n"), "{algorithm:?}");
                    let mut png = Vec::new();
                    assert_eq!(write_png(&view, &opts, &mut png).unwrap(), 1);
                    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
                }
                // The viewer's picture (`--treemap pixels`), which notes the
                // tiles laid out: every folder of the chain an open box in
                // its parent's, the file the one leaf.
                let picture =
                    Picture::draw(&view, &paint, 40, 12, (8, 16), None, Base::default()).unwrap();
                picture.tiles().to_vec()
            })
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(drawn.len(), DEPTH + 1);
        let whole = drawn[0].rect;
        for (level, tile) in drawn[..DEPTH].iter().enumerate() {
            assert_eq!(tile.kind, DrawnKind::Box { open: true }, "{level}");
            let level_id = u32::try_from(level).unwrap();
            assert_eq!((tile.id, tile.parent), (level_id + 1, level_id));
            assert_eq!(tile.rect, whole, "{level}");
        }
        assert_eq!(drawn[DEPTH].kind, DrawnKind::Leaf);
        assert_eq!(drawn[DEPTH].rect, whole);
    });
}

/// A call made on a [`Record`].
#[derive(Debug, Clone, PartialEq)]
enum Call {
    Tile(Rect, Rgb),
    Label(Rect, u32, u32, u32, Vec<String>, Rgb),
    Swatch(u32, u32, u32, Rgb),
    Text(u32, u32, String, Rgb),
}

/// A canvas that records each call made on it, in order: what the SVG
/// writer and the PNG rasteriser are each given.
#[derive(Debug, Default)]
struct Record(Vec<Call>);

impl Canvas for Record {
    fn tile(&mut self, rect: Rect, rgb: Rgb) -> io::Result<()> {
        self.0.push(Call::Tile(rect, rgb));
        Ok(())
    }

    fn label(
        &mut self,
        clip: Rect,
        left: u32,
        baseline: u32,
        step: u32,
        lines: &[String],
        ink: Rgb,
    ) -> io::Result<()> {
        self.0
            .push(Call::Label(clip, left, baseline, step, lines.to_vec(), ink));
        Ok(())
    }

    fn swatch(&mut self, x: u32, y: u32, side: u32, rgb: Rgb) -> io::Result<()> {
        self.0.push(Call::Swatch(x, y, side, rgb));
        Ok(())
    }

    fn text(&mut self, left: u32, baseline: u32, text: &str, ink: Rgb) -> io::Result<()> {
        self.0
            .push(Call::Text(left, baseline, text.to_owned(), ink));
        Ok(())
    }
}

/// What a walk painted, noted and queued.
#[derive(Debug, PartialEq)]
struct Painted {
    calls: Vec<Call>,
    labels: Vec<(Rect, u32, u32, Vec<String>, Rgb)>,
    tiles: u64,
    drawn: Option<Vec<Drawn>>,
}

/// Walks the scan in `view` from its root as [`super::draw`] does, with the
/// walk (`recursive` false) or the reference.
fn painted(
    view: &dyn TreeView,
    opts: &PictureOpts<'_>,
    within: &Within<'_>,
    recursive: bool,
) -> Painted {
    let metrics = Metrics::of(opts);
    let mut canvas = Record::default();
    let mut walk = Walk {
        view,
        opts,
        metrics,
        canvas: &mut canvas,
        class_of: within.class_of.map_or_else(
            || Cow::Owned(classes_of(view, opts.paint.classes)),
            Cow::Borrowed,
        ),
        known: within.dominant,
        base: within.base,
        labels: Vec::new(),
        tiles: 0,
        drawn: within.note.then(Vec::new),
    };
    let root = view.node(0);
    let area = Rect::new(0, 0, metrics.width, metrics.map_h);
    let folder = within.base.folder.filter(|_| within.base.depth > 0);
    if recursive {
        walk.reference_block(&root, area, 0, folder).unwrap();
    } else {
        walk.block(&root, area, 0, folder).unwrap();
    }
    let Walk {
        labels,
        tiles,
        drawn,
        ..
    } = walk;
    Painted {
        calls: canvas.0,
        labels: labels
            .into_iter()
            .map(|l| (l.clip, l.left, l.baseline, l.lines, l.ink))
            .collect(),
        tiles,
        drawn,
    }
}

/// The walk as it was before it kept its own stack: `block` and `lay`
/// calling each other once a folder level. The walk is held to it.
impl Walk<'_, '_, '_> {
    fn reference_block(
        &mut self,
        dir: &Node,
        area: Rect,
        depth: u32,
        folder: Option<usize>,
    ) -> io::Result<()> {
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
        if self.opts.algorithm == Algorithm::Gp && file_weight > 0 && dir_weight > 0 {
            let whole = u128::from(file_weight) + u128::from(dir_weight);
            let (files_area, dirs_area) = cut(area, u128::from(file_weight), whole);
            self.reference_lay(dir.id, &files, files_area, &|i| rank(i))?;
            self.reference_lay(dir.id, &dirs, dirs_area, &|i| rank(files_n + i))?;
        } else {
            let all: Vec<(Item, u64)> = files.into_iter().chain(dirs).collect();
            self.reference_lay(dir.id, &all, area, &rank)?;
        }
        Ok(())
    }

    fn reference_lay(
        &mut self,
        dir: u32,
        items: &[(Item, u64)],
        area: Rect,
        folder: &dyn Fn(usize) -> Option<usize>,
    ) -> io::Result<()> {
        if items.is_empty() || area.w == 0 || area.h == 0 {
            return Ok(());
        }
        let weights: Vec<(u64, usize)> = items
            .iter()
            .enumerate()
            .map(|(i, &(_, w))| (w, i))
            .collect();
        let laid = layout(&weights, area, self.opts.algorithm, 1);
        let paint = &self.opts.paint;
        for tile in &laid.tiles {
            match items[tile.id].0 {
                Item::Entry(id) => {
                    let node = self.view.node(id);
                    let folder = folder(tile.id);
                    let open = paint.depth.is_none_or(|cap| node.depth < cap.max(1))
                        && node.last_id > node.id;
                    if node.is_dir() && open && tile.rect.w >= 2 && tile.rect.h >= 2 {
                        self.note(id, dir, tile.rect, DrawnKind::Box { open: true });
                        self.reference_block(&node, tile.rect, node.depth, folder)?;
                    } else {
                        self.note(id, dir, tile.rect, DrawnKind::Leaf);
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
                        self.leaf(tile.rect, color, &name, Some(node.size(paint.size)))?;
                    }
                }
                Item::Files(dir, count) => {
                    self.note(dir, dir, tile.rect, DrawnKind::Files);
                    let class = self.dominant(dir, true);
                    let color = paint.pack.class(class);
                    self.leaf(tile.rect, color, &format!("{count} files"), None)?;
                }
            }
        }
        if let Some(small) = &laid.small {
            self.note(dir, dir, small.rect, DrawnKind::Small);
            let color = paint.pack.class(Class::Other);
            let label = format!("+{} small", small.ids.len());
            self.leaf(small.rect, color, &label, None)?;
        }
        Ok(())
    }
}

/// The extensions a random tree's files get, one of each class and none.
const EXTENSIONS: [&str; 8] = ["rs", "jpg", "zip", "db", "o", "pdf", "", "xyz"];

/// An entry of a random tree: whether it is a folder, which folder before
/// it holds it, its size, its extension and its modification time.
type Entry = (bool, usize, u64, usize, i64);

/// The ncdu export of the tree whose root is a folder and whose entries
/// after it are `entries`: entry `i` goes into one of the four folders
/// made last before it (so the tree has depth), or with `pick`'s top bit
/// into any of them.
fn random_tree(entries: &[Entry]) -> String {
    let mut kids: Vec<Vec<usize>> = vec![Vec::new(); entries.len() + 1];
    let mut folders = vec![0];
    for (i, &(folder, pick, ..)) in entries.iter().enumerate() {
        let n = folders.len();
        let parent = if pick >> 63 == 1 {
            folders[pick % n]
        } else {
            folders[n - 1 - pick % n.min(4)]
        };
        kids[parent].push(i + 1);
        if folder {
            folders.push(i + 1);
        }
    }
    let mut json = String::from(r#"[1,2,{"progname":"ncdu","timestamp":2114380800},"#);
    write_entry(&mut json, 0, entries, &kids);
    json.push(']');
    json
}

fn write_entry(json: &mut String, at: usize, entries: &[Entry], kids: &[Vec<usize>]) {
    let (folder, size, extension, mtime) = if at == 0 {
        (true, 0, 0, 0)
    } else {
        let (folder, _, size, extension, mtime) = entries[at - 1];
        (folder, size, extension, mtime)
    };
    let name = match (at, folder) {
        (0, _) => "/r".to_owned(),
        (_, true) => format!("d{at}"),
        (_, false) if EXTENSIONS[extension].is_empty() => format!("f{at}"),
        (_, false) => format!("f{at}.{}", EXTENSIONS[extension]),
    };
    let fields = format!(
        r#"{{"name":"{name}","asize":{size},"dsize":{},"mtime":{mtime}}}"#,
        size.div_ceil(4096) * 4096
    );
    if folder {
        let _ = write!(json, "[{fields}");
        for &kid in &kids[at] {
            json.push(',');
            write_entry(json, kid, entries, kids);
        }
        json.push(']');
    } else {
        json.push_str(&fields);
    }
}

fn entries() -> impl Strategy<Value = Vec<Entry>> {
    let size = prop_oneof![
        6 => 1u64..100_000_000,
        2 => Just(0u64),
        2 => 1u64..100,
        1 => (1u64 << 40)..(1u64 << 45),
    ];
    let entry = (
        prop::bool::weighted(0.35),
        any::<usize>(),
        size,
        0..EXTENSIONS.len(),
        0i64..2_000_000_000,
    );
    prop::collection::vec(entry, 0..60)
}

/// The options a picture is drawn with: the layout, `--pool-files`,
/// `--depth`, `--color-by` (0 to 3), the size, the picture's width and
/// height, and where it stands in the scan, whether it notes its tiles
/// and whether the viewer gives the folders' dominant classes.
type Options = (
    bool,
    bool,
    Option<u32>,
    u8,
    bool,
    (u16, u16),
    (u32, Option<usize>),
    bool,
    bool,
);

fn options() -> impl Strategy<Value = Options> {
    (
        any::<bool>(),
        any::<bool>(),
        prop::option::of(0u32..5),
        0u8..4,
        any::<bool>(),
        (
            prop_oneof![1u16..40, 40u16..700],
            prop_oneof![1u16..30, 30u16..500],
        ),
        (0u32..3, prop::option::of(0usize..6)),
        any::<bool>(),
        any::<bool>(),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    /// On random trees, under each layout, `--pool-files`, `--depth`,
    /// colouring, size and picture size, in a zoomed viewer's picture or
    /// `render`'s, the walk paints the tiles the recursive walk painted, in
    /// its order, and queues the same labels and notes the same tiles: the
    /// SVG and PNG written from them are the same bytes.
    #[test]
    fn p5_sec_21_the_walk_paints_what_the_recursive_walk_painted(
        entries in entries(),
        options in options(),
    ) {
        let (gp, pool_files, depth, color_by, apparent, (width, height), base, note, known) =
            options;
        let json = random_tree(&entries);
        let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu)).unwrap().arena;
        let rollup = roll_up(&mut arena);
        let view = ArenaView::new(&arena, &rollup, PathBuf::from("/r"));
        let (pack, classes) = (Pack::mocha(), Classes::vendored());
        let opts = PictureOpts {
            paint: PaintOpts {
                color_by: match color_by {
                    0 => ColorBy::Type,
                    1 => ColorBy::Folder,
                    2 => ColorBy::Level,
                    _ => ColorBy::Age,
                },
                depth,
                pool_files,
                size: if apparent { SizeKind::Apparent } else { SizeKind::Allocated },
                now: 2_000_000_000,
                ..paint_opts(&pack, &classes)
            },
            algorithm: if gp { Algorithm::Gp } else { Algorithm::Squarify },
            width,
            height,
            title: "/r".to_owned(),
            legend: Vec::new(),
            summary: String::new(),
        };
        // A viewer's own answer for some folders, the walk's for the rest.
        let dominant = |id: u32| {
            (id % 3 == 1).then_some(Dominant {
                tree: Class::ALL[id as usize % 7],
                own: Class::ALL[(id as usize + 3) % 7],
            })
        };
        let within = Within {
            base: Base {
                depth: base.0,
                folder: base.1,
            },
            class_of: None,
            dominant: known.then_some(&dominant as &dyn Fn(u32) -> Option<Dominant>),
            note,
        };
        let walked = painted(&view, &opts, &within, false);
        let reference = painted(&view, &opts, &within, true);
        prop_assert_eq!(walked, reference);
    }
}

/// An ncdu export of a folder `/w` holding `files` files and `folders`
/// folders of `files` files each, at the end of a chain of `depth` folders
/// `d`. The files' sizes are within a tenth of each other, so in a picture
/// of 640×480 each has a tile of its own.
fn wide(depth: usize, folders: usize, files: usize) -> String {
    let add_files = |json: &mut String| {
        for i in 0..files {
            let size = 1_000_000 + 1_000 * (i % 97);
            let _ = write!(json, r#",{{"name":"f{i}","asize":{size},"dsize":{size}}}"#);
        }
    };
    let mut json = String::from(r#"[1,2,{"progname":"ncdu","timestamp":2114380800},"#);
    json.push_str(r#"[{"name":"/w","asize":0,"dsize":0}"#);
    for _ in 0..depth {
        json.push_str(r#",[{"name":"d","asize":0,"dsize":0}"#);
    }
    add_files(&mut json);
    for k in 0..folders {
        let _ = write!(json, r#",[{{"name":"s{k}","asize":0,"dsize":0}}"#);
        add_files(&mut json);
        json.push(']');
    }
    json.push_str(&"]".repeat(depth));
    json.push_str("]]");
    json
}

/// A folder of thousands of entries puts thousands of tiles on the walk's
/// stack at once, beside every later sibling of the folders above it, and
/// each is painted. A folder holding 1,000 files and three folders of 1,000
/// files each is drawn tile for tile as the recursive walk drew it, 4,000
/// tiles; a folder of 3,000 files at the end of a chain of 5,000 folders
/// is 3,000 tiles in `render`'s SVG and PNG, and 3,000 leaves under the
/// chain's 5,000 open boxes in the viewer's picture.
#[test]
fn p5_sec_21_every_tile_of_a_wide_folder_is_drawn() {
    const FILES: usize = 1_000;
    const DEPTH: usize = 5_000;
    const BRISTLES: usize = 3_000;
    let (pack, classes) = (Pack::mocha(), Classes::vendored());
    let paint = paint_opts(&pack, &classes);
    let opts = |algorithm| PictureOpts {
        paint: paint.clone(),
        algorithm,
        width: 640,
        height: 480,
        title: "/w".to_owned(),
        legend: vec![(Class::Other, 100.0)],
        summary: String::new(),
    };

    // Thousands of tiles at one level, and three folders of as many.
    let mut arena = import(wide(0, 3, FILES).as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/w"));
    let within = Within {
        note: true,
        ..Within::default()
    };
    for algorithm in [Algorithm::Squarify, Algorithm::Gp] {
        let opts = opts(algorithm);
        let walked = painted(&view, &opts, &within, false);
        let reference = painted(&view, &opts, &within, true);
        assert_eq!(reference.tiles, 4 * FILES as u64, "{algorithm:?}");
        assert_eq!(walked.tiles, reference.tiles, "{algorithm:?}");
        assert!(
            walked == reference,
            "{algorithm:?}: not the recursive walk's picture"
        );
    }

    // A chain with a wide end: thousands of tiles at the bottom of a deep
    // tree, which the recursive walk cannot reach on a test's stack.
    let mut arena = import(
        wide(DEPTH, 0, BRISTLES).as_bytes(),
        Some(ImportFormat::Ncdu),
    )
    .unwrap()
    .arena;
    let rollup = roll_up(&mut arena);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/w"));
    for algorithm in [Algorithm::Squarify, Algorithm::Gp] {
        let opts = opts(algorithm);
        let mut svg = Vec::new();
        let tiles = write_svg(&view, &opts, &mut svg).unwrap();
        assert_eq!(tiles, BRISTLES as u64, "{algorithm:?} svg");
        let mut png = Vec::new();
        let tiles = write_png(&view, &opts, &mut png).unwrap();
        assert_eq!(tiles, BRISTLES as u64, "{algorithm:?} png");
    }
    let picture = Picture::draw(&view, &paint, 80, 30, (8, 16), None, Base::default()).unwrap();
    let drawn = picture.tiles();
    assert_eq!(drawn.len(), DEPTH + BRISTLES);
    let last = u32::try_from(DEPTH).unwrap();
    for (level, tile) in drawn[..DEPTH].iter().enumerate() {
        assert_eq!(tile.kind, DrawnKind::Box { open: true }, "{level}");
    }
    let mut leaves: Vec<u32> = drawn[DEPTH..]
        .iter()
        .map(|tile| {
            assert_eq!((tile.kind, tile.parent), (DrawnKind::Leaf, last));
            tile.id
        })
        .collect();
    leaves.sort_unstable();
    let bristles = u32::try_from(BRISTLES).unwrap();
    assert!(leaves.into_iter().eq(last + 1..=last + bristles));
}
