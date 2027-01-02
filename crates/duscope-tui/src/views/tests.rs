//! P4-TUI-05: the views `1`–`4`, the sort, the labels, the colour modes,
//! the packs, the mask, the panes' focus, `?`, `y` and `o`. The canvas's
//! example tree, as the earlier packages draw it, is what the snapshots
//! show; the checks read the screen, the tiles and the key map.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use duscope_core::arena::Arena;
use duscope_core::interchange::import::{ImportFormat, import};
use duscope_core::query::{ArenaView, TreeView};
use duscope_core::rollup::{RollUp, roll_up};
use duscope_testkit::golden;
use duscope_treemap::cells::{Color, Depth};
use duscope_treemap::packs::Pack;
use duscope_treemap::paint::{ColorBy, Glyphs, LsColors};
use ratatui_core::backend::TestBackend;
use ratatui_core::buffer::Buffer;
use ratatui_core::style::Color as Shown;
use ratatui_core::terminal::Terminal;

use crate::app::{clipboard_allowed, folder_line, osc52};
use crate::cursor::tests::{char, first_frame, key, press};
use crate::cursor::{Dir, Nav};
use crate::keys::{ALL, Action};
use crate::panes::tests::{classes, mockup, opts, status};
use crate::views::Tab;
use crate::widgets::Canvas;
use crate::zoom::Map;
use crate::{App, Effects, Flow, Input, snapshot};

fn id_of(view: &dyn TreeView, path: &str) -> u32 {
    (0..view.len())
        .find(|&id| view.path(id) == path.as_bytes())
        .unwrap_or_else(|| panic!("no {path}"))
}

fn viewer<'a>(
    view: &'a ArenaView<'a>,
    pack: &'a Pack,
    classes: &'a duscope_core::rules::Classes,
) -> App<'a> {
    App::new(
        view,
        opts(pack, classes, ColorBy::Type),
        Depth::TrueColor,
        Some(Path::new("/Users/alex")),
        status(view),
        None,
    )
}

fn mockup_view(tree: &(Arena, RollUp)) -> ArenaView<'_> {
    ArenaView::new(&tree.0, &tree.1, PathBuf::from("/Users/alex/Library"))
}

fn text_of(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 0..buf.area.height {
        for x in 0..buf.area.width {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

/// The rows of the map's pane at 120 columns, the right column left out.
fn map_text(buf: &Buffer) -> String {
    let mut out = String::new();
    for y in 3..buf.area.height.saturating_sub(1) {
        for x in 0..84.min(buf.area.width) {
            out.push_str(buf[(x, y)].symbol());
        }
        out.push('\n');
    }
    out
}

fn row(buf: &Buffer, y: u16) -> String {
    let mut out = String::new();
    for x in 0..buf.area.width {
        out.push_str(buf[(x, y)].symbol());
    }
    out
}

/// Runs `script` on `app` drawn at `w`×`h`, then returns the terminal.
fn play(app: &mut App<'_>, w: u16, h: u16, script: &[Event]) -> Terminal<TestBackend> {
    let mut terminal = first_frame(app, w, h);
    for event in script {
        press(app, &mut terminal, event);
    }
    terminal
}

const SIZES: [(u16, u16); 3] = [(160, 45), (120, 40), (80, 24)];

#[test]
fn p4_tui_05_the_three_tables_are_the_design_systems_at_each_size() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    for (tab, name) in [('2', "list"), ('3', "largest"), ('4', "types")] {
        for (w, h) in SIZES {
            let mut app = viewer(&view, &mocha, &classes);
            let mut terminal = first_frame(&app, w, h);
            assert_eq!(press(&mut app, &mut terminal, &char(tab)), Flow::Redraw);
            let buf = terminal.backend().buffer();
            golden(&format!("view_{name}_mockup_{w}x{h}.snap"), &snapshot(buf));
            let text = text_of(buf);
            // The tab in the header is the active one, bold in the text
            // colour on surface1; the table stands where the map did.
            let header = row(buf, 0);
            let label = format!("{tab} {name}");
            let x = header.find(&label).unwrap();
            let x = u16::try_from(header[..x].chars().count()).unwrap();
            assert_eq!(buf[(x, 0)].bg, Shown::Rgb(0x45, 0x47, 0x5a), "{header}");
            assert!(row(buf, 2).contains(&format!("╭─ {name} · ")), "{text}");
            // The design system's table: the header in the title colour, a
            // double rule, a row marked ▸ in the text colour, bold.
            let (rule_y, _) = (0..h)
                .map(|y| (y, row(buf, y)))
                .find(|(_, r)| r.contains("═╪═"))
                .unwrap_or_else(|| panic!("no rule:\n{text}"));
            let head = row(buf, rule_y - 1);
            let x = u16::try_from(head.chars().position(char::is_alphabetic).unwrap()).unwrap();
            assert_eq!(buf[(x, rule_y - 1)].fg, Shown::Rgb(0xb4, 0xbe, 0xfe));
            assert!(text.contains('▸'), "{text}");
            // The right column stays, as the map's does.
            if w >= 110 {
                assert!(text.contains("selected"), "{text}");
                assert!(text.contains("in com.apple.Safari"), "{text}");
                assert!(text.contains("by type"), "{text}");
            } else {
                assert!(text.contains("selected"), "{text}");
            }
        }
    }
}

#[test]
fn p4_tui_05_the_list_follows_the_cursors_folder_and_the_arrows_walk_it() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = play(&mut app, 120, 40, &[char('2')]);
    let buf = terminal.backend().buffer();
    let text = text_of(buf);
    assert!(
        row(buf, 2).contains("list · ~/Library/Caches/com.apple.Safari"),
        "{text}"
    );
    // The largest first, the cursor on the first.
    let wal = id_of(&view, "Caches/com.apple.Safari/Cache.db-wal");
    assert_eq!(app.selected(), wal);
    // ↓ walks down the list, sorted as the siblings pane is.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Down)),
        Flow::Redraw
    );
    assert_eq!(
        app.selected(),
        id_of(&view, "Caches/com.apple.Safari/Cache.db")
    );
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Up)),
        Flow::Redraw
    );
    assert_eq!(app.selected(), wal);
    // ← and → are the map's, nothing on a list.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Left)),
        Flow::Wait
    );
    // ⌫ goes up the path, the list then shows the parent folder.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Backspace)),
        Flow::Redraw
    );
    assert!(row(terminal.backend().buffer(), 2).contains("list · ~/Library/Caches "));
    // ⏎ goes back down.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    // G walks to the last; g back.
    assert_eq!(press(&mut app, &mut terminal, &char('G')), Flow::Redraw);
    assert_ne!(app.selected(), wal);
    assert_eq!(press(&mut app, &mut terminal, &char('g')), Flow::Redraw);
    assert_eq!(app.selected(), wal);
}

#[test]
fn p4_tui_05_the_largest_view_ranks_the_files_and_enter_shows_the_map() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = play(&mut app, 120, 40, &[char('3')]);
    // The biggest file first: the selection the viewer opens on.
    let wal = id_of(&view, "Caches/com.apple.Safari/Cache.db-wal");
    assert_eq!(app.selected(), wal);
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("Cache.db-wal"), "{text}");
    // ↓ moves the cursor to the next largest file wherever it is; the
    // selected pane follows.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Down)),
        Flow::Redraw
    );
    let next = app.selected();
    assert_ne!(next, wal);
    let size_of = |id: u32| view.node(id).allocated;
    assert!(size_of(next) <= size_of(wal));
    // ⏎ shows it on the map.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    assert_eq!(app.selected(), next);
    assert!(row(terminal.backend().buffer(), 2).contains("treemap · "));
}

#[test]
fn p4_tui_05_the_types_view_lists_the_classes_and_enter_filters_the_map() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = play(&mut app, 120, 40, &[char('4')]);
    let text = text_of(terminal.backend().buffer());
    for class in ["data", "archives", "binaries", "other"] {
        assert!(text.contains(class), "{class}\n{text}");
    }
    // ⏎ on the first row keeps that class on the map, and the map shows.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    let buf = terminal.backend().buffer();
    let title = row(buf, 2);
    assert!(title.contains("filter: type: data"), "{title}");
    // Files of other classes are gone from the cells; the pane still
    // frames the map.
    assert!(title.contains("treemap"), "{title}");
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Esc)),
        Flow::Redraw
    );
    assert!(!row(terminal.backend().buffer(), 2).contains("filter"));
}

#[test]
fn p4_tui_05_snapshots_of_the_colour_modes_and_c_cycles_them() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let ls = LsColors {
        executable: None,
        suffixes: vec![(".dmg".to_owned(), Color::Rgb(255, 0, 0))],
    };
    app.with_ls_colors(ls);
    for (i, (mode, title)) in [
        ("folder", "top folder"),
        ("level", "depth"),
        ("age", "age"),
        ("lscolors", "LS_COLORS"),
        ("type", "file type"),
    ]
    .iter()
    .enumerate()
    {
        assert_eq!(
            press(&mut app, &mut terminal, &char('c')),
            Flow::Redraw,
            "{mode}"
        );
        let buf = terminal.backend().buffer();
        assert!(
            row(buf, 2).contains(&format!("color: {title}")),
            "{i} {mode}: {}",
            row(buf, 2)
        );
        if *mode != "type" {
            golden(
                &format!("view_color_{mode}_mockup_120x40.snap"),
                &snapshot(buf),
            );
        }
    }
}

#[test]
fn p4_tui_05_c_and_p_forget_the_maps_and_pictures_painted() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let packs: Vec<Pack> = ["mocha", "dracula"]
        .iter()
        .map(|n| Pack::named(n).unwrap())
        .collect();
    let mut app = viewer(&view, &mocha, &classes);
    app.with_packs(&packs);
    app.draw_in_pixels_unencoded((10, 20));
    let mut terminal = first_frame(&app, 120, 40);
    let z = KeyCode::Char('z');
    press(&mut app, &mut terminal, &key(z));
    press(&mut app, &mut terminal, &char('Z'));
    assert!(app.cursor().kept() >= 2, "{}", app.cursor().kept());
    assert!(app.pictures_kept() >= 2, "{}", app.pictures_kept());
    press(&mut app, &mut terminal, &char('c'));
    assert_eq!(app.cursor().kept(), 1, "c repainted once for the frame");
    assert_eq!(app.pictures_kept(), 1);
    press(&mut app, &mut terminal, &key(z));
    press(&mut app, &mut terminal, &char('p'));
    assert_eq!(app.cursor().kept(), 1);
    assert_eq!(app.pictures_kept(), 1);
    // `p` went to Dracula: the status colour of the map's frame says so.
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(3, 2)].fg, Shown::Rgb(0xbd, 0x93, 0xf9));
    let text = text_of(buf);
    assert!(text.contains("theme: dracula"), "{text}");
}

#[test]
fn p4_tui_05_snapshots_of_the_packs_p_cycles_through() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let packs: Vec<Pack> = ["mocha", "dracula", "light"]
        .iter()
        .map(|n| Pack::named(n).unwrap())
        .collect();
    let mut app = viewer(&view, &mocha, &classes);
    app.with_packs(&packs);
    let mut terminal = first_frame(&app, 120, 40);
    for name in ["dracula", "light"] {
        assert_eq!(press(&mut app, &mut terminal, &char('p')), Flow::Redraw);
        let buf = terminal.backend().buffer();
        let text = text_of(buf);
        assert!(text.contains(&format!("theme: {name}")), "{text}");
        golden(
            &format!("view_pack_{name}_mockup_120x40.snap"),
            &snapshot(buf),
        );
    }
    // Round to the first pack again.
    assert_eq!(press(&mut app, &mut terminal, &char('p')), Flow::Redraw);
    assert!(text_of(terminal.backend().buffer()).contains("theme: mocha"));
}

#[test]
fn p4_tui_05_p_does_nothing_with_one_pack_or_no_colours() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(press(&mut app, &mut terminal, &char('p')), Flow::Wait);
    let no_color = Pack::named("no-color").unwrap();
    let packs = vec![no_color.clone(), mocha.clone()];
    let mut app = App::new(
        &view,
        opts(&no_color, &classes, ColorBy::Type),
        Depth::None,
        Some(Path::new("/Users/alex")),
        status(&view),
        None,
    );
    app.with_packs(&packs);
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(press(&mut app, &mut terminal, &char('p')), Flow::Wait);
}

#[test]
fn p4_tui_05_snapshots_of_the_sorts_and_the_siblings_pane_shows_them() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    for sort in ["name", "newest", "count", "size"] {
        assert_eq!(press(&mut app, &mut terminal, &char('s')), Flow::Redraw);
        let buf = terminal.backend().buffer();
        let text = text_of(buf);
        if sort == "size" {
            assert!(
                !text.contains("by name") && !text.contains("by count"),
                "{text}"
            );
        } else {
            assert!(text.contains(&format!("by {sort} · in ")), "{sort}\n{text}");
            golden(
                &format!("view_sort_{sort}_mockup_120x40.snap"),
                &snapshot(buf),
            );
        }
    }
    // The list reads the same sort.
    press(&mut app, &mut terminal, &char('s'));
    let terminal = play(&mut app, 120, 40, &[char('2')]);
    let text = text_of(terminal.backend().buffer());
    assert!(
        row(terminal.backend().buffer(), 2).contains("· by name"),
        "{text}"
    );
}

#[test]
fn p4_tui_05_t_labels_tiles_of_at_least_8_by_2_and_only_those() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    assert!(!map_text(terminal.backend().buffer()).contains("Cache.db"));
    let before = app.cursor().kept();
    assert_eq!(press(&mut app, &mut terminal, &char('t')), Flow::Redraw);
    assert!(app.cursor().kept() <= before.max(1));
    let buf = terminal.backend().buffer();
    golden("view_labels_mockup_120x40.snap", &snapshot(buf));
    // The largest file's tile carries its name and size; a name shorter
    // than the tile, within the map's pane.
    let map = app.map();
    let raw = (0..view.len())
        .find(|&id| view.name(id).as_ref() == b"Docker.raw")
        .unwrap();
    let tile = map.tiles().iter().find(|t| t.id == raw).unwrap();
    assert!(tile.rect.w >= 8 && tile.rect.h / 2 >= 2, "{tile:?}");
    let top = 3 + tile.rect.y.div_ceil(2);
    assert!(row(buf, top).contains("Docker.raw"), "{}", row(buf, top));
    assert!(row(buf, top + 1).contains("8.7G"), "{}", row(buf, top + 1));
    // A leaf narrower than 8 columns carries no label.
    let small = map
        .tiles()
        .iter()
        .find(|t| t.kind == duscope_treemap::paint::DrawnKind::Leaf && t.rect.w < 8)
        .unwrap();
    let name = String::from_utf8_lossy(&view.name(small.id)).into_owned();
    assert!(
        !map_text(buf).contains(&name) || view.node(small.id).is_dir(),
        "{name}"
    );
    // Off again.
    assert_eq!(press(&mut app, &mut terminal, &char('t')), Flow::Redraw);
    assert!(!map_text(terminal.backend().buffer()).contains("Cache.db-wal"));
}

#[test]
fn p4_tui_05_the_mask_hides_tiles_without_a_new_layout_and_esc_clears_it() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let map_before: Vec<_> = app.map().tiles().to_vec();
    // `/` opens the prompt, typed on the key line.
    assert_eq!(press(&mut app, &mut terminal, &char('/')), Flow::Redraw);
    for c in "*.db".chars() {
        assert_eq!(press(&mut app, &mut terminal, &char(c)), Flow::Redraw);
    }
    let buf = terminal.backend().buffer();
    let key_row = row(buf, 39);
    assert!(key_row.contains(" >  *.db▌"), "{key_row}");
    assert!(!key_row.contains("quit"), "{key_row}");
    // Enter applies it: the same tiles, some painted out.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    let buf = terminal.backend().buffer();
    let map = app.map();
    assert_eq!(map.tiles(), map_before.as_slice());
    assert!(row(buf, 2).contains("filter: *.db"), "{}", row(buf, 2));
    golden("view_mask_glob_mockup_120x40.snap", &snapshot(buf));
    // The tile of a `.dmg` is painted out; one of the `.db` shows.
    let hidden = id_of(&view, "Caches/Homebrew/Cask/docker--4.35.0,172550.dmg");
    let shown_id = id_of(&view, "Caches/com.apple.Safari/Cache.db");
    let tile_at = |map: &Map, id: u32| -> (u16, u16) {
        let tile = map.tiles().iter().find(|t| t.id == id).unwrap();
        (
            1 + tile.rect.x + tile.rect.w / 2,
            3 + u16::midpoint(tile.rect.y, tile.rect.y + tile.rect.h) / 2,
        )
    };
    let base = Shown::Rgb(0x1e, 0x1e, 0x2e);
    let (x, y) = tile_at(&map, shown_id);
    assert_ne!(buf[(x, y)].bg, base, "the .db tile shows");
    let (x, y) = tile_at(&map, hidden);
    assert_eq!(
        (buf[(x, y)].bg, buf[(x, y)].symbol()),
        (base, " "),
        "the .dmg tile is painted out"
    );
    // The arrows leave the hidden tiles alone: moving from the mask's
    // leftover never lands on a dmg.
    for _ in 0..40 {
        press(&mut app, &mut terminal, &key(KeyCode::Right));
        press(&mut app, &mut terminal, &key(KeyCode::Down));
        assert_ne!(app.selected(), hidden);
    }
    // Esc clears the mask first; the map is as before.
    let cleared_row = |t: &Terminal<TestBackend>| row(t.backend().buffer(), 2);
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Esc)),
        Flow::Redraw
    );
    assert!(!cleared_row(&terminal).contains("filter"));
    let map = app.map();
    let (x, y) = tile_at(&map, hidden);
    assert_ne!(terminal.backend().buffer()[(x, y)].bg, base);
}

/// A view of `view` that notes each entry read through it.
struct Counting<'a> {
    view: &'a ArenaView<'a>,
    read: RefCell<Vec<bool>>,
}

impl Counting<'_> {
    /// How many entries were read.
    fn read(&self) -> usize {
        self.read.borrow().iter().filter(|&&r| r).count()
    }

    fn note(&self, id: u32) {
        self.read.borrow_mut()[usize::try_from(id).unwrap()] = true;
    }
}

impl TreeView for Counting<'_> {
    fn len(&self) -> u32 {
        self.view.len()
    }
    fn node(&self, id: u32) -> duscope_core::query::Node {
        self.note(id);
        self.view.node(id)
    }
    fn root_path(&self) -> &Path {
        self.view.root_path()
    }
    fn full_attrs(&self) -> bool {
        self.view.full_attrs()
    }
    fn name(&self, id: u32) -> std::borrow::Cow<'_, [u8]> {
        self.note(id);
        self.view.name(id)
    }
}

/// A root holding one file and `n` files a thousandth of its size each,
/// which no map can give tiles of their own.
fn pooled(n: usize) -> (Arena, RollUp) {
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/pool"}"#);
    let big = n * 1000;
    let _ = write!(json, r#",{{"name":"big","asize":{big},"dsize":{big}}}"#);
    for i in 0..n {
        let _ = write!(json, r#",{{"name":"f{i:07}","asize":1,"dsize":1}}"#);
    }
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

#[test]
fn p4_tui_05_a_pool_larger_than_the_walk_budget_is_read_once() {
    use std::cell::RefCell;
    use std::collections::HashMap;

    use duscope_core::rules::Class;
    use duscope_treemap::paint::{DrawnKind, classes_of};

    use crate::mask::{Mask, WALK_BUDGET};
    use crate::panes::{Context, ranks};

    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let paint = opts(&mocha, &classes, ColorBy::Type);
    // A pool within the budget and one past it are read whole, by the
    // mask's one pass over the scan: none of their files is an archive,
    // so both are painted out. A second map under the mask reads its own
    // tiles' entries alone.
    for n in [5_000, WALK_BUDGET + 40_000] {
        let tree = pooled(n);
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/pool"));
        let counting = Counting {
            view: &view,
            read: RefCell::new(vec![false; usize::try_from(view.len()).unwrap()]),
        };
        let class_of = classes_of(&view, &classes);
        let dominant = RefCell::new(HashMap::new());
        let ranks = ranks(&view, &paint);
        let ctx = Context {
            view: &view,
            opts: &paint,
            class_of: &class_of,
            dominant: &dominant,
            ranks: &ranks,
            root: "/pool",
            root_parent: "/",
        };
        let map = Map::paint(&ctx, 0, 80, 20, false);
        let pool = map
            .tiles()
            .iter()
            .position(|t| t.kind == DrawnKind::Small && t.id == 0)
            .unwrap_or_else(|| panic!("no pool: {:?}", map.tiles()));
        let counted = Context {
            view: &counting,
            ..ctx
        };
        let mask = Mask::class(Class::Archives);
        let hidden = mask.hidden_tiles(&counted, &map);
        let read = counting.read();
        assert_eq!(read, n + 2, "{n} files: {read} read");
        assert!(hidden.tile(pool), "{n} files");
        counting.read.borrow_mut().fill(false);
        let other = Map::paint(&ctx, 0, 60, 16, false);
        let _ = mask.hidden_tiles(&counted, &other);
        let read = counting.read();
        assert!(read <= other.tiles().len() + 1, "{n} files: {read} read");
    }
    // Under `--pool-files` the files' tile reads the folder's files alone:
    // an archive in a folder beside them, too small for a tile of its own,
    // does not show it.
    let json = r#"[1,2,{"progname":"ncdu"},[{"name":"/pool"},
        [{"name":"sub"},{"name":"x.zip","asize":1,"dsize":1}],
        {"name":"a","asize":3000,"dsize":3000},{"name":"b","asize":2000,"dsize":2000}]]"#;
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/pool"));
    let mut paint = paint;
    paint.pool_files = true;
    let class_of = classes_of(&view, &classes);
    let dominant = RefCell::new(HashMap::new());
    let ranks = ranks(&view, &paint);
    let ctx = Context {
        view: &view,
        opts: &paint,
        class_of: &class_of,
        dominant: &dominant,
        ranks: &ranks,
        root: "/pool",
        root_parent: "/",
    };
    let map = Map::paint(&ctx, 0, 80, 20, false);
    let files = map
        .tiles()
        .iter()
        .position(|t| t.kind == DrawnKind::Files && t.id == 0)
        .unwrap_or_else(|| panic!("no files' tile: {:?}", map.tiles()));
    assert!(
        Mask::class(Class::Archives)
            .hidden_tiles(&ctx, &map)
            .tile(files)
    );
    assert!(
        !Mask::class(Class::Other)
            .hidden_tiles(&ctx, &map)
            .tile(files)
    );
}

/// A view of `view` that counts the entries read through it, and the
/// blocks of 256 ids that a reader keeping the 32 it used last, as the
/// index's does, would read for them: what a frame costs on a saved scan.
struct Reads<'a> {
    view: &'a ArenaView<'a>,
    reads: std::cell::Cell<usize>,
    blocks: RefCell<std::collections::VecDeque<u32>>,
    missed: std::cell::Cell<usize>,
}

impl<'a> Reads<'a> {
    fn new(view: &'a ArenaView<'a>) -> Reads<'a> {
        Reads {
            view,
            reads: std::cell::Cell::new(0),
            blocks: RefCell::new(std::collections::VecDeque::new()),
            missed: std::cell::Cell::new(0),
        }
    }

    /// The entries read and the blocks missed since the last call.
    fn take(&self) -> (usize, usize) {
        (self.reads.replace(0), self.missed.replace(0))
    }

    fn note(&self, id: u32) {
        self.reads.set(self.reads.get() + 1);
        let block = id / 256;
        let mut blocks = self.blocks.borrow_mut();
        if let Some(at) = blocks.iter().position(|&b| b == block) {
            blocks.remove(at);
        } else {
            self.missed.set(self.missed.get() + 1);
            blocks.truncate(31);
        }
        blocks.push_front(block);
    }
}

impl TreeView for Reads<'_> {
    fn len(&self) -> u32 {
        self.view.len()
    }
    fn node(&self, id: u32) -> duscope_core::query::Node {
        self.note(id);
        self.view.node(id)
    }
    fn root_path(&self) -> &Path {
        self.view.root_path()
    }
    fn full_attrs(&self) -> bool {
        self.view.full_attrs()
    }
    fn name(&self, id: u32) -> std::borrow::Cow<'_, [u8]> {
        self.note(id);
        self.view.name(id)
    }
}

/// A root of `n` files whose sizes and times follow neither their ids nor
/// each other, and a folder of a few: no sort reads them in id order.
fn shuffled(n: usize) -> (Arena, RollUp) {
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/big"}"#);
    for i in 0..n {
        let size = (i * 7919 % 10_007 + 1) * 64;
        let mtime = 1_000_000 + i * 104_729 % 99_991;
        let _ = write!(
            json,
            r#",{{"name":"f{i:06}","asize":{size},"dsize":{size},"mtime":{mtime}}}"#
        );
    }
    json.push_str(r#",[{"name":"sub"},{"name":"a","asize":10,"dsize":10}]"#);
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

#[test]
fn p4_tui_05_a_frame_in_a_large_folder_reads_what_it_draws() {
    // The siblings pane of a folder of 20,000: a frame that only moves
    // reads the rows it draws, whatever the sort, and adds up its `… n
    // more` rows without reading the rest; a sort or a mask reads the
    // folder once, in id order, a block at a time.
    const N: usize = 20_000;
    let tree = shuffled(N);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/big"));
    let reads = Reads::new(&view);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = App::new(
        &reads,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let mut terminal = first_frame(&app, 160, 45);
    // The blocks the folder fills: a sort reads them twice, once for the
    // sizes and the mask and once in `sort_ids`, each time in id order;
    // and a few for the ancestors and the panes.
    let once = 2 * (N / 256 + 1) + 32;
    let mut frame = |event: &Event, what: &str| {
        reads.take();
        assert_eq!(
            press(&mut app, &mut terminal, event),
            Flow::Redraw,
            "{what}"
        );
        let (read, missed) = reads.take();
        let text = text_of(terminal.backend().buffer());
        (read, missed, text)
    };
    let (read, _, text) = frame(&key(KeyCode::Tab), "the siblings pane");
    assert!(text.contains("more"), "{text}");
    assert!(read < 2_000, "a focus change read {read} entries");
    for sort in ["name", "newest", "count", "size"] {
        let (read, missed, text) = frame(&char('s'), sort);
        assert!(text.contains(&format!("s sort {sort}")), "{text}");
        assert!(
            missed <= once,
            "by {sort}: {missed} blocks for {read} reads"
        );
        for what in ["a move", "a page"] {
            let event = if what == "a move" {
                key(KeyCode::Down)
            } else {
                key(KeyCode::PageDown)
            };
            let (read, _, text) = frame(&event, what);
            assert!(text.contains("more"), "{text}");
            assert!(read < 2_000, "by {sort}, {what} read {read} entries");
        }
    }
    // A mask that keeps half of them: the folder read once, in id order,
    // and the map's tiles; then frames as before.
    for c in "/f00*".chars() {
        frame(&char(c), "the prompt");
    }
    let (read, missed, _) = frame(&key(KeyCode::Enter), "the mask");
    assert!(
        missed <= 2 * once,
        "a mask: {missed} blocks for {read} reads"
    );
    for _ in 0..3 {
        let (read, _, text) = frame(&key(KeyCode::Down), "a move under the mask");
        assert!(text.contains("more"), "{text}");
        assert!(read < 2_000, "a move under the mask read {read} entries");
    }
}

/// A root of `folders` folders of `files` empty files each.
fn folders(folders: usize, files: usize) -> (Arena, RollUp) {
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/many"}"#);
    for d in 0..folders {
        let _ = write!(json, r#",[{{"name":"d{d:03}"}}"#);
        for f in 0..files {
            let size = f + d + 1;
            let _ = write!(
                json,
                r#",{{"name":"f{f:05}","asize":{size},"dsize":{size}}}"#
            );
        }
        json.push(']');
    }
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

#[test]
fn p4_tui_05_a_mask_reads_a_list_and_the_largest_files_within_one_budget() {
    use crate::mask::WALK_BUDGET;

    // A hundred folders of 4,100 files, none of which the mask keeps: the
    // filter's frame reads the scan once, and the list of the root shows
    // none of its folders; the largest files are ranked from the first
    // entries the budget allows, and the title says so.
    const FILES: usize = 4_100;
    let tree = folders(100, FILES);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/many"));
    let counting = Counting {
        view: &view,
        read: RefCell::new(vec![false; usize::try_from(view.len()).unwrap()]),
    };
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = App::new(
        &counting,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let mut terminal = first_frame(&app, 120, 40);
    // The cursor on the largest folder, the list on the root's folders.
    press(&mut app, &mut terminal, &key(KeyCode::Backspace));
    press(&mut app, &mut terminal, &char('2'));
    for c in "/*.zip".chars() {
        press(&mut app, &mut terminal, &char(c));
    }
    counting.read.borrow_mut().fill(false);
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    let read = counting.read();
    assert_eq!(read, 100 * (FILES + 1) + 1, "the list read {read} entries");
    let text = text_of(terminal.backend().buffer());
    let first = row(terminal.backend().buffer(), 5);
    assert!(
        !first.starts_with("│d") && !text.contains("more"),
        "the list shows a folder:\n{text}"
    );
    // The largest files.
    counting.read.borrow_mut().fill(false);
    press(&mut app, &mut terminal, &char('3'));
    let read = counting.read();
    assert!(
        read <= WALK_BUDGET + 5_000,
        "the largest files read {read} entries"
    );
    let title = row(terminal.backend().buffer(), 2);
    assert!(
        title.contains("· 0 files in the first 262,144 entries · filter: *.zip"),
        "{title}"
    );
}

#[test]
fn p4_tui_05_the_prompt_takes_text_cancels_and_refuses_what_is_no_glob() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 80, 24);
    press(&mut app, &mut terminal, &char('/'));
    golden(
        "view_prompt_mockup_80x24.snap",
        &snapshot(terminal.backend().buffer()),
    );
    // Keys typed into the prompt are its text, not the viewer's.
    press(&mut app, &mut terminal, &char('q'));
    assert_eq!(app.on(&char('s')), Flow::Redraw);
    let row_of = |t: &Terminal<TestBackend>| row(t.backend().buffer(), 23);
    press(&mut app, &mut terminal, &key(KeyCode::Backspace));
    let text = row_of(&terminal);
    assert!(text.contains(">  q▌"), "{text}");
    // Esc cancels, the map as it was; Ctrl-C quits from the prompt.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Esc)),
        Flow::Redraw
    );
    assert!(!row_of(&terminal).contains('▌'));
    assert_eq!(app.filter, None);
    press(&mut app, &mut terminal, &char('/'));
    assert_eq!(
        app.on(&Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL
        ))),
        Flow::Quit
    );
    // A bad glob stays in the prompt, with why on the key line.
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 100, 30);
    press(&mut app, &mut terminal, &char('/'));
    for c in "[a".chars() {
        press(&mut app, &mut terminal, &char(c));
    }
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    let text = row(terminal.backend().buffer(), 29);
    assert!(
        text.contains("[a") && text.contains("not a filter"),
        "{text}"
    );
    assert!(app.filter.is_none());
    // An empty prompt clears the mask.
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 100, 30);
    for c in "/*.db".chars() {
        press(&mut app, &mut terminal, &char(c));
    }
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    assert!(app.filter.is_some());
    // `/` reopens it on the same text; `⌫` deletes back to nothing.
    press(&mut app, &mut terminal, &char('/'));
    assert!(row(terminal.backend().buffer(), 29).contains("*.db"));
    for _ in 0..4 {
        press(&mut app, &mut terminal, &key(KeyCode::Backspace));
    }
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    assert!(app.filter.is_none());
}

#[test]
fn p4_tui_05_tab_focuses_the_panes_and_the_arrows_act_in_them() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let accent = Shown::Rgb(0xf9, 0xe2, 0xaf);
    let tab = key(KeyCode::Tab);
    let back = Event::Key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    // ⇥: the siblings pane, its frame in the accent colour; the arrows
    // walk it.
    assert_eq!(press(&mut app, &mut terminal, &tab), Flow::Redraw);
    let buf = terminal.backend().buffer();
    let x = 120 - 35;
    assert_eq!(buf[(x, 14)].fg, accent, "{}", row(buf, 14));
    golden("view_focus_siblings_mockup_120x40.snap", &snapshot(buf));
    let wal = app.selected();
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Down)),
        Flow::Redraw
    );
    assert_ne!(app.selected(), wal);
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Up)),
        Flow::Redraw
    );
    assert_eq!(app.selected(), wal);
    // The other arrows do nothing there.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Right)),
        Flow::Wait
    );
    // ⇥ again: the legend. ↓ moves its marker; ⏎ filters the map to that
    // row; Esc clears the filter and keeps the focus.
    assert_eq!(press(&mut app, &mut terminal, &tab), Flow::Redraw);
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Down)),
        Flow::Redraw
    );
    assert_eq!(app.selected(), wal, "the legend's cursor is its own");
    let buf = terminal.backend().buffer();
    let marked: Vec<String> = (29..39)
        .map(|y| row(buf, y))
        .filter(|r| r.contains('▸'))
        .collect();
    assert_eq!(marked.len(), 1, "{marked:?}");
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    let buf = terminal.backend().buffer();
    let title = row(buf, 2);
    assert!(title.contains("filter: type: "), "{title}");
    golden(
        "view_focus_legend_filter_mockup_120x40.snap",
        &snapshot(buf),
    );
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Esc)),
        Flow::Redraw
    );
    assert!(!row(terminal.backend().buffer(), 2).contains("filter"));
    assert_eq!(
        app.selected(),
        wal,
        "Esc cleared the filter, it did not ascend"
    );
    // ⇥ a third time: the map again; the arrows move on it. Shift-⇥ goes
    // back the other way round.
    assert_eq!(press(&mut app, &mut terminal, &tab), Flow::Redraw);
    assert_eq!(press(&mut app, &mut terminal, &back), Flow::Redraw);
    assert_eq!(press(&mut app, &mut terminal, &back), Flow::Redraw);
    let buf = terminal.backend().buffer();
    assert_eq!(buf[(x, 14)].fg, accent, "Shift-⇥ twice: the siblings");
    // The folded layout has one pane to look at: ⇥ does nothing there.
    let mut folded_app = viewer(&view, &mocha, &classes);
    let mut folded = first_frame(&folded_app, 100, 30);
    assert_eq!(press(&mut folded_app, &mut folded, &tab), Flow::Wait);
}

/// The legend's rows of `buf` from row `top` on, in the right column of a
/// 120-column screen, that carry the `▸` marker.
fn legend_marked(buf: &Buffer, top: u16) -> Vec<String> {
    (top..buf.area.height - 1)
        .map(|y| row(buf, y).chars().skip(85).collect::<String>())
        .filter(|r| r.contains('▸'))
        .collect()
}

#[test]
fn p4_tui_05_with_the_facts_over_the_legend_the_keys_act_on_the_map() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let keys = |t: &Terminal<TestBackend>| row(t.backend().buffer(), 39);
    let tab = key(KeyCode::Tab);
    press(&mut app, &mut terminal, &tab);
    press(&mut app, &mut terminal, &tab);
    assert!(keys(&terminal).contains("⏎ filter"), "{}", keys(&terminal));
    // `i` covers the siblings and the legend: the key line is the map's,
    // and neither `⏎ filter` nor `⇥ pane` is offered where they do nothing.
    assert_eq!(press(&mut app, &mut terminal, &char('i')), Flow::Redraw);
    let line = keys(&terminal);
    assert!(line.contains("⌫ up   z zoom"), "{line}");
    assert!(!line.contains("filter") && !line.contains("pane"), "{line}");
    assert_eq!(press(&mut app, &mut terminal, &tab), Flow::Wait);
    // The arrows and ⏎ act on the map, not on the legend hidden under the
    // facts: no filter is set.
    press(&mut app, &mut terminal, &key(KeyCode::Down));
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    assert_eq!(app.filter, None);
    assert!(!row(terminal.backend().buffer(), 2).contains("filter"));
    // Closing the facts brings the legend back, and the focus with it, on
    // the row it was on.
    assert_eq!(press(&mut app, &mut terminal, &char('i')), Flow::Redraw);
    assert!(keys(&terminal).contains("⏎ filter"), "{}", keys(&terminal));
    let buf = terminal.backend().buffer();
    let marked = legend_marked(buf, 29);
    assert_eq!(marked.len(), 1, "{marked:?}");
    assert!(
        row(buf, 30)
            .chars()
            .skip(85)
            .collect::<String>()
            .contains('▸'),
        "the first row: {marked:?}"
    );
}

#[test]
fn p4_tui_05_enter_in_a_legend_a_resize_shortened_filters_by_a_row_it_lists() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let tab = key(KeyCode::Tab);
    press(&mut app, &mut terminal, &tab);
    press(&mut app, &mut terminal, &tab);
    for _ in 0..3 {
        assert_eq!(
            press(&mut app, &mut terminal, &key(KeyCode::Down)),
            Flow::Redraw
        );
    }
    // 24 rows leave the legend two rows and `… n more`: the marker is on
    // the last row it lists, and ⏎ filters by that row.
    let mut terminal = first_frame(&app, 120, 24);
    let buf = terminal.backend().buffer();
    let text = text_of(buf);
    let marked = legend_marked(buf, 18);
    assert_eq!(marked.len(), 1, "{text}");
    assert!(text.contains("more"), "{text}");
    let label = marked[0]
        .split('■')
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .unwrap()
        .trim_end_matches('…')
        .to_owned();
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    let title = row(terminal.backend().buffer(), 2);
    assert!(
        title.contains(&format!("filter: type: {label}")),
        "{label}: {title}"
    );
}

/// The keys a help label names, each as its code and whether Ctrl is
/// held: the named keys as words (`Esc`, `PgUp`, ASCII's `arrows`,
/// `enter`, `bksp`, `tab`), `Ctrl-` before a letter, and every other
/// character a key of its own (`←↓↑→`, `hjkl`, `⏎`).
fn label_keys(label: &str) -> Vec<(KeyCode, bool)> {
    let mut keys = Vec::new();
    for word in label.split_whitespace() {
        let named = match word {
            "Esc" => Some(KeyCode::Esc),
            "Home" => Some(KeyCode::Home),
            "End" => Some(KeyCode::End),
            "PgUp" => Some(KeyCode::PageUp),
            "PgDn" => Some(KeyCode::PageDown),
            "enter" => Some(KeyCode::Enter),
            "bksp" => Some(KeyCode::Backspace),
            "tab" => Some(KeyCode::Tab),
            "Shift-⇥" | "Shift-tab" => Some(KeyCode::BackTab),
            _ => None,
        };
        if let Some(code) = named {
            keys.push((code, false));
        } else if word == "arrows" {
            for code in [KeyCode::Left, KeyCode::Down, KeyCode::Up, KeyCode::Right] {
                keys.push((code, false));
            }
        } else if let Some(letter) = word.strip_prefix("Ctrl-") {
            let mut chars = letter.chars();
            let c = chars.next().unwrap_or_else(|| panic!("{word}"));
            assert_eq!(chars.next(), None, "{word}");
            keys.push((KeyCode::Char(c.to_ascii_lowercase()), true));
        } else {
            for c in word.chars() {
                let code = match c {
                    '←' => KeyCode::Left,
                    '↓' => KeyCode::Down,
                    '↑' => KeyCode::Up,
                    '→' => KeyCode::Right,
                    '⏎' => KeyCode::Enter,
                    '⌫' => KeyCode::Backspace,
                    '⇥' => KeyCode::Tab,
                    c => KeyCode::Char(c),
                };
                keys.push((code, false));
            }
        }
    }
    keys
}

/// Every action the viewer answers, each at its place in [`place`].
const EVERY: [Action; 33] = [
    Action::Quit,
    Action::Back,
    Action::Nav(Nav::Move(Dir::Left)),
    Action::Nav(Nav::Move(Dir::Down)),
    Action::Nav(Nav::Move(Dir::Up)),
    Action::Nav(Nav::Move(Dir::Right)),
    Action::Nav(Nav::Open),
    Action::Nav(Nav::Up),
    Action::Nav(Nav::Zoom),
    Action::Nav(Nav::Out),
    Action::Nav(Nav::Reset),
    Action::Nav(Nav::First),
    Action::Nav(Nav::Last),
    Action::Nav(Nav::PageUp),
    Action::Nav(Nav::PageDown),
    Action::View(Tab::Treemap),
    Action::View(Tab::List),
    Action::View(Tab::Largest),
    Action::View(Tab::Types),
    Action::Sort,
    Action::Labels,
    Action::Color,
    Action::Pack,
    Action::Filter,
    Action::FocusNext,
    Action::FocusPrev,
    Action::Facts,
    Action::Help,
    Action::Copy,
    Action::Open,
    Action::Mark,
    Action::MarkPane,
    Action::Rescan,
];

/// The place of `action` in [`EVERY`]. The match has no wildcard: an
/// action, a move, a direction or a view added to the viewer does not
/// compile until it has an arm here and a place in [`EVERY`], which the
/// help test then requires a key for.
fn place(action: Action) -> usize {
    match action {
        Action::Quit => 0,
        Action::Back => 1,
        Action::Nav(nav) => match nav {
            Nav::Move(dir) => match dir {
                Dir::Left => 2,
                Dir::Down => 3,
                Dir::Up => 4,
                Dir::Right => 5,
            },
            Nav::Open => 6,
            Nav::Up => 7,
            Nav::Zoom => 8,
            Nav::Out => 9,
            Nav::Reset => 10,
            Nav::First => 11,
            Nav::Last => 12,
            Nav::PageUp => 13,
            Nav::PageDown => 14,
        },
        Action::View(tab) => match tab {
            Tab::Treemap => 15,
            Tab::List => 16,
            Tab::Largest => 17,
            Tab::Types => 18,
        },
        Action::Sort => 19,
        Action::Labels => 20,
        Action::Color => 21,
        Action::Pack => 22,
        Action::Filter => 23,
        Action::FocusNext => 24,
        Action::FocusPrev => 25,
        Action::Facts => 26,
        Action::Help => 27,
        Action::Copy => 28,
        Action::Open => 29,
        Action::Mark => 30,
        Action::MarkPane => 31,
        Action::Rescan => 32,
    }
}

#[test]
fn p4_tui_05_question_mark_lists_exactly_the_bindings_in_the_key_map() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    for (w, h) in [(160, 45), (80, 24)] {
        let mut app = viewer(&view, &mocha, &classes);
        let mut terminal = first_frame(&app, w, h);
        assert_eq!(press(&mut app, &mut terminal, &char('?')), Flow::Redraw);
        let buf = terminal.backend().buffer();
        let text = text_of(buf);
        golden(&format!("view_help_mockup_{w}x{h}.snap"), &snapshot(buf));
        assert!(row(buf, 2).contains("keys"), "{text}");
        // Every binding of the map, its keys and its words, each once, and
        // nothing else between the frame's borders.
        let mut expected: Vec<String> = ALL
            .iter()
            .map(|b| format!("{:<11} {}", b.keys(false), b.what))
            .collect();
        let mut shown: Vec<String> = Vec::new();
        let body: Vec<String> = (3..h - 2).map(|y| row(buf, y)).collect();
        let half = w / 2;
        for line in &body {
            // The two columns of the frame's inside.
            let left: String = line.chars().skip(1).take(usize::from(half) - 1).collect();
            let right: String = line
                .chars()
                .skip(usize::from(half))
                .take(usize::from(half) - 1)
                .collect();
            for cell in [left, right] {
                let cell = cell.trim_end().trim_end_matches('│').trim_end().to_owned();
                if !cell.is_empty() {
                    shown.push(cell);
                }
            }
        }
        expected.sort();
        shown.sort();
        assert_eq!(shown, expected, "{w}x{h}\n{text}");
        // `?` again, or Esc, closes it; the other keys are not the map's
        // while it is open.
        assert_eq!(press(&mut app, &mut terminal, &char('s')), Flow::Wait);
        assert_eq!(press(&mut app, &mut terminal, &char('?')), Flow::Redraw);
        assert!(!text_of(terminal.backend().buffer()).contains("this help"));
        press(&mut app, &mut terminal, &char('?'));
        assert_eq!(
            press(&mut app, &mut terminal, &key(KeyCode::Esc)),
            Flow::Redraw
        );
        assert!(!text_of(terminal.backend().buffer()).contains("this help"));
        assert_eq!(press(&mut app, &mut terminal, &char('?')), Flow::Redraw);
        assert_eq!(app.on(&char('q')), Flow::Quit);
    }
    // What each row names is what its keys are, key for key, written
    // with UTF-8 or without: a key the label names is bound, and a key
    // bound is in the label.
    for binding in ALL {
        let strokes: HashSet<(KeyCode, bool)> =
            binding.strokes.iter().map(|s| (s.code, s.ctrl)).collect();
        assert_eq!(strokes.len(), binding.strokes.len(), "{}", binding.label);
        for label in [binding.label, binding.ascii] {
            let named = label_keys(label);
            let keys: HashSet<(KeyCode, bool)> = named.iter().copied().collect();
            assert_eq!(keys.len(), named.len(), "a key named twice in {label:?}");
            assert_eq!(keys, strokes, "{label:?} and its keys");
        }
    }
    // Every action the viewer has is bound to a key, and so listed.
    for (i, action) in EVERY.iter().enumerate() {
        assert_eq!(place(*action), i, "{action:?}");
        assert!(
            ALL.iter()
                .flat_map(|b| b.strokes)
                .any(|s| s.action == *action),
            "{action:?} has no key"
        );
    }
    for stroke in ALL.iter().flat_map(|b| b.strokes) {
        assert_eq!(EVERY.get(place(stroke.action)), Some(&stroke.action));
    }
}

#[test]
fn p4_tui_05_without_utf_8_the_help_and_the_tables_keep_to_ascii() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let opts_ascii = duscope_treemap::paint::PaintOpts {
        glyphs: Glyphs::Ascii,
        ..opts(&mocha, &classes, ColorBy::Type)
    };
    let mut app = App::new(
        &view,
        opts_ascii,
        Depth::TrueColor,
        Some(Path::new("/Users/alex")),
        status(&view),
        None,
    );
    let mut terminal = first_frame(&app, 120, 40);
    for key_press in ['2', '3', '4', '1', '?'] {
        press(&mut app, &mut terminal, &char(key_press));
        let snap = snapshot(terminal.backend().buffer());
        let screen = snap.split("--- styles").next().unwrap();
        assert!(screen.is_ascii(), "{key_press}:\n{screen}");
    }
}

#[test]
fn p4_tui_05_y_copies_with_osc_52_and_falls_back_to_the_key_line() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    // A terminal that takes it: the sequence, nothing else, and `copied`
    // with the path on the key line until the next key.
    let bytes = Rc::new(RefCell::new(Vec::<u8>::new()));
    let sink = Rc::clone(&bytes);
    let mut app = viewer(&view, &mocha, &classes);
    app.with_effects(Effects {
        write: Box::new(move |b| {
            sink.borrow_mut().extend_from_slice(b);
            Ok(())
        }),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(press(&mut app, &mut terminal, &char('y')), Flow::Redraw);
    let path = duscope_core::query::abs_path(&view, app.selected());
    assert_eq!(*bytes.borrow(), osc52(&path));
    assert_eq!(
        osc52(b"/a"),
        b"\x1b]52;c;L2E=\x1b\\",
        "OSC 52, the clipboard, base64"
    );
    let key_row = row(terminal.backend().buffer(), 39);
    assert!(
        key_row.starts_with(" copied /Users/alex/Library/Caches/com.apple.Safari/Cache.db-wal"),
        "{key_row}"
    );
    // The next key, bound or not, brings the keys back.
    assert_eq!(press(&mut app, &mut terminal, &char('x')), Flow::Redraw);
    assert!(row(terminal.backend().buffer(), 39).contains("q quit"));
    assert_eq!(press(&mut app, &mut terminal, &char('x')), Flow::Wait);

    // Where the terminal does not take it: the path, no bytes.
    for (name, value) in [
        ("TERM_PROGRAM", "Apple_Terminal"),
        ("TMUX", "/tmp/tmux/1,2,3"),
        ("TERM", "linux"),
        ("TERM", "screen-256color"),
    ] {
        let bytes = Rc::new(RefCell::new(Vec::<u8>::new()));
        let sink = Rc::clone(&bytes);
        let mut app = viewer(&view, &mocha, &classes);
        app.with_effects(Effects {
            write: Box::new(move |b| {
                sink.borrow_mut().extend_from_slice(b);
                Ok(())
            }),
            env: Box::new(move |var| (var == name).then(|| value.into())),
            ..Effects::default()
        });
        let mut terminal = first_frame(&app, 80, 24);
        press(&mut app, &mut terminal, &char('y'));
        assert!(bytes.borrow().is_empty(), "{name}={value}");
        let key_row = row(terminal.backend().buffer(), 23);
        assert!(key_row.starts_with(" path "), "{name}: {key_row}");
        // A path that does not fit keeps its end.
        assert!(key_row.trim_end().ends_with("Cache.db-wal"), "{key_row}");
    }
    assert!(clipboard_allowed(
        &(Box::new(|_: &str| None) as Box<dyn Fn(&str) -> _>)
    ));
}

#[test]
fn p4_tui_05_the_arrows_in_an_empty_legend_or_types_table_do_nothing() {
    // A scan of an empty folder: no legend rows, no classes; the arrows
    // there find nothing to move to, and nothing to subtract one from.
    let json = r#"[1,2,{"progname":"ncdu"},[{"name":"/empty"}]]"#;
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/empty"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    press(&mut app, &mut terminal, &key(KeyCode::BackTab));
    let keys = row(terminal.backend().buffer(), 39);
    assert!(keys.contains("c color"), "the legend has the focus: {keys}");
    for code in [KeyCode::Down, KeyCode::Up, KeyCode::End, KeyCode::PageDown] {
        assert_eq!(press(&mut app, &mut terminal, &key(code)), Flow::Wait);
    }
    press(&mut app, &mut terminal, &key(KeyCode::Tab));
    press(&mut app, &mut terminal, &char('4'));
    for code in [KeyCode::Down, KeyCode::Up, KeyCode::End, KeyCode::PageDown] {
        assert_eq!(press(&mut app, &mut terminal, &key(code)), Flow::Wait);
    }
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Wait
    );
}

#[test]
fn p4_tui_05_y_says_path_not_copied_under_a_tmux_term_without_tmux_set() {
    // A shell that dropped `TMUX` (`env -u TMUX`, `sudo`) keeps the
    // `TERM` tmux set: the sequence would stop at tmux as it does with
    // `TMUX` set, so the key line must not say it was copied.
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    for term in ["tmux", "tmux-256color", "tmux-direct"] {
        let bytes = Rc::new(RefCell::new(Vec::<u8>::new()));
        let sink = Rc::clone(&bytes);
        let mut app = viewer(&view, &mocha, &classes);
        app.with_effects(Effects {
            write: Box::new(move |b| {
                sink.borrow_mut().extend_from_slice(b);
                Ok(())
            }),
            env: Box::new(move |var| (var == "TERM").then(|| term.into())),
            ..Effects::default()
        });
        let mut terminal = first_frame(&app, 120, 40);
        press(&mut app, &mut terminal, &char('y'));
        assert!(bytes.borrow().is_empty(), "TERM={term}");
        let key_row = row(terminal.backend().buffer(), 39);
        assert!(key_row.starts_with(" path "), "TERM={term}: {key_row}");
    }
}

#[test]
fn p4_tui_05_o_refuses_a_path_that_is_not_absolute() {
    // A saved scan names its own root, and any file may claim to be one:
    // a root that is not an absolute path would reach the file manager's
    // command line as an option (`-a`) or a URL. It goes nowhere, and the
    // key line says why.
    let tree = mockup();
    for root in ["-a/X.app", "https://host/x", "Library", "-R"] {
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from(root));
        let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
        let opened = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
        let log = Rc::clone(&opened);
        let mut app = viewer(&view, &mocha, &classes);
        app.with_effects(Effects {
            open: Box::new(move |path| {
                log.borrow_mut().push(path.to_owned());
                Ok(())
            }),
            ..Effects::default()
        });
        let mut terminal = first_frame(&app, 120, 40);
        assert_eq!(
            press(&mut app, &mut terminal, &char('o')),
            Flow::Redraw,
            "{root:?}"
        );
        assert!(
            opened.borrow().is_empty(),
            "{root:?}: {:?}",
            opened.borrow()
        );
        let key_row = row(terminal.backend().buffer(), 39);
        assert!(
            key_row.contains("could not show it: the scan's root is not an absolute path"),
            "{root:?}: {key_row}"
        );
    }
}

#[test]
fn p4_tui_05_o_shows_the_selection_through_the_effect_it_was_given() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let opened = Rc::new(RefCell::new(Vec::<PathBuf>::new()));
    let log = Rc::clone(&opened);
    let mut app = viewer(&view, &mocha, &classes);
    app.with_effects(Effects {
        open: Box::new(move |path| {
            log.borrow_mut().push(path.to_owned());
            Ok(())
        }),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(press(&mut app, &mut terminal, &char('o')), Flow::Wait);
    assert_eq!(
        *opened.borrow(),
        [PathBuf::from(
            "/Users/alex/Library/Caches/com.apple.Safari/Cache.db-wal"
        )]
    );
    // A failed start says why on the key line, and the key line recovers.
    let mut app = viewer(&view, &mocha, &classes);
    app.with_effects(Effects {
        open: Box::new(|_| Err(std::io::Error::other("no file manager"))),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(press(&mut app, &mut terminal, &char('o')), Flow::Redraw);
    assert!(row(terminal.backend().buffer(), 39).contains("could not show it: no file manager"));
    assert_eq!(press(&mut app, &mut terminal, &char('x')), Flow::Redraw);
    assert!(!row(terminal.backend().buffer(), 39).contains("could not show"));
}

#[test]
fn p5_walk_10_where_no_file_manager_answered_the_key_line_shows_the_folder() {
    // The binary says `o`'s command lines are done and none succeeded: the
    // folder holding the path, to copy, in place of the keys until the next
    // key; the root, which nothing holds, itself. Spelled as names are: a
    // control character as its escape. Longer than the row: cut from the
    // front, its end shown.
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    // Past the row: the escapes' columns count, and the 97 after `'…` (120
    // columns, less the first, the words, the quotes and `…`) are the
    // spelled end. A control character, like `;`, has the path quoted.
    let long = format!("/{}", "a-long-folder-name/".repeat(6));
    let spelled = format!("{long}odd\\x1b]0;PWNED\\x07name");
    for (path, shown) in [
        (
            "/Users/alex/Library/Caches/com.apple.Safari/Cache.db-wal".to_owned(),
            " not shown · folder /Users/alex/Library/Caches/com.apple.Safari".to_owned(),
        ),
        ("/".to_owned(), " not shown · folder /".to_owned()),
        (
            "/Users/alex/odd\x1b]0;PWNED\x07name/x".to_owned(),
            " not shown · folder '/Users/alex/odd\\x1b]0;PWNED\\x07name'".to_owned(),
        ),
        (
            format!("{long}odd\x1b]0;PWNED\x07name/x"),
            format!(" not shown · folder '…{}'", &spelled[spelled.len() - 97..]),
        ),
    ] {
        let flow = app.input(Input::NotShown(PathBuf::from(&path)));
        assert_eq!(flow, Flow::Redraw, "{path:?}");
        terminal
            .draw(|f| app.draw(f.area(), f.buffer_mut()))
            .unwrap();
        let key_row = row(terminal.backend().buffer(), 39);
        assert_eq!(key_row.trim_end(), shown, "{path:?}");
    }
    // A byte that is not UTF-8 shows as U+FFFD, as in names on the map;
    // outside ASCII, it has the path quoted.
    let path = <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(b"/tmp/a\xff/x");
    app.input(Input::NotShown(PathBuf::from(path)));
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let key_row = row(terminal.backend().buffer(), 39);
    assert_eq!(key_row.trim_end(), " not shown · folder '/tmp/a\u{FFFD}'");
    assert_eq!(press(&mut app, &mut terminal, &char('x')), Flow::Redraw);
    assert!(row(terminal.backend().buffer(), 39).contains("q quit"));
}

/// The shells a test pastes into, where they are installed: `sh` always.
const SHELLS: [&str; 5] = ["/bin/sh", "/bin/bash", "/bin/dash", "/bin/zsh", "/bin/ksh"];

/// What `shell` gives for `line` pasted after `printf '[%s]'`, run in
/// `env`'s work folder: each word it reads in brackets, and anything else
/// it wrote (on stderr).
fn pasted(env: &duscope_testkit::TestEnv, shell: &str, line: &str) -> (String, String) {
    let out = std::process::Command::new(shell)
        .arg("-c")
        .arg(format!("printf '[%s]' {line}"))
        .env_clear()
        .envs(env.vars())
        .env("PATH", "/usr/bin:/bin")
        .current_dir(env.work_dir())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn p5_walk_10_the_folder_line_is_shell_quoted_where_the_path_holds_a_metacharacter() {
    // The folder line is there to be pasted into a shell. A path with any
    // character but ASCII letters, digits and `/._-+,:@%` is shown in single
    // quotes, a quote as `'"'"'`; a plain one as it is. Pasted, each is one
    // word, the folder's own spelling, and runs nothing its names hold. A
    // backslash is drawn doubled, as the viewer draws every one, and read
    // doubled: one word that runs nothing, but not the folder's spelling.
    let env = duscope_testkit::TestEnv::new();
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let shells: Vec<&str> = SHELLS
        .into_iter()
        .filter(|shell| Path::new(shell).exists())
        .collect();
    assert!(shells.contains(&"/bin/sh"), "{shells:?}");
    let b = |n: usize| "b".repeat(n);
    let a = "a".repeat(120);
    let long = format!("/{}pkg$(echo PWNED >&2)", "a-long-folder-name/".repeat(6));
    let same = |path: &str| (path.to_owned(), path.to_owned(), path.to_owned());
    // The folder, its line, and what a shell reads from that line.
    let cases: Vec<(String, String, String)> = vec![
        same("/Users/alex/Library/Caches/com.apple.Safari"),
        same("/srv/a-b_c.d+e,f:g@h%i"),
        (
            "/tmp/pkg$(echo PWNED >&2)".into(),
            "'/tmp/pkg$(echo PWNED >&2)'".into(),
            "/tmp/pkg$(echo PWNED >&2)".into(),
        ),
        (
            "/tmp/a`echo PWNED >&2`b".into(),
            "'/tmp/a`echo PWNED >&2`b'".into(),
            "/tmp/a`echo PWNED >&2`b".into(),
        ),
        (
            "/tmp/a;echo PWNED >&2".into(),
            "'/tmp/a;echo PWNED >&2'".into(),
            "/tmp/a;echo PWNED >&2".into(),
        ),
        (
            "/tmp/my folder".into(),
            "'/tmp/my folder'".into(),
            "/tmp/my folder".into(),
        ),
        (
            "/tmp/it's".into(),
            r#"'/tmp/it'"'"'s'"#.into(),
            "/tmp/it's".into(),
        ),
        (
            "/tmp/x';echo PWNED >&2;'".into(),
            r#"'/tmp/x'"'"';echo PWNED >&2;'"'"''"#.into(),
            "/tmp/x';echo PWNED >&2;'".into(),
        ),
        (
            r"/tmp/a\';echo PWNED >&2;'b".into(),
            r#"'/tmp/a\\'"'"';echo PWNED >&2;'"'"'b'"#.into(),
            r"/tmp/a\\';echo PWNED >&2;'b".into(),
        ),
        ("/tmp/*".into(), "'/tmp/*'".into(), "/tmp/*".into()),
        ("/tmp/café".into(), "'/tmp/café'".into(), "/tmp/café".into()),
        (
            "/tmp/a\nb".into(),
            r"'/tmp/a\x0ab'".into(),
            r"/tmp/a\x0ab".into(),
        ),
        // Cut: the end inside the quotes, `…` where the cut is; a quote's
        // spelling whole or gone, wherever the cut falls (97 columns).
        (
            long.clone(),
            format!("'…{}'", &long[long.len() - 97..]),
            format!("…{}", &long[long.len() - 97..]),
        ),
        (
            format!("/d/{a}'{}", b(92)),
            format!(r#"'…'"'"'{}'"#, b(92)),
            format!("…'{}", b(92)),
        ),
        (
            format!("/d/{a}'{}", b(93)),
            format!("'…{}'", b(93)),
            format!("…{}", b(93)),
        ),
        (
            format!("/d/{a}'{}", b(94)),
            format!("'…{}'", b(94)),
            format!("…{}", b(94)),
        ),
        (
            format!("/d/{a}'{}", b(95)),
            format!("'…{}'", b(95)),
            format!("…{}", b(95)),
        ),
        (
            format!("/d/{a}'{}", b(96)),
            format!("'…{}'", b(96)),
            format!("…{}", b(96)),
        ),
    ];
    for (folder, line, read) in &cases {
        app.input(Input::NotShown(Path::new(folder).join("x")));
        terminal
            .draw(|f| app.draw(f.area(), f.buffer_mut()))
            .unwrap();
        let key_row = row(terminal.backend().buffer(), 39);
        assert_eq!(
            key_row.trim_end(),
            format!(" not shown · folder {line}"),
            "{folder:?}"
        );
        for shell in &shells {
            assert_eq!(
                pasted(&env, shell, line),
                (format!("[{read}]"), String::new()),
                "{shell}: {line}"
            );
        }
    }
    // Without UTF-8 the cut is `~`, inside the quotes too: no home folder.
    let opts_ascii = duscope_treemap::paint::PaintOpts {
        glyphs: Glyphs::Ascii,
        ..opts(&mocha, &classes, ColorBy::Type)
    };
    let mut app = App::new(
        &view,
        opts_ascii,
        Depth::TrueColor,
        Some(Path::new("/Users/alex")),
        status(&view),
        None,
    );
    let mut terminal = first_frame(&app, 120, 40);
    app.input(Input::NotShown(PathBuf::from(format!(
        "/d/{a}'{}/x",
        b(96)
    ))));
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let key_row = row(terminal.backend().buffer(), 39);
    let line = format!("'~{}'", b(96));
    assert_eq!(key_row.trim_end(), format!(" not shown - folder {line}"));
    for shell in &shells {
        assert_eq!(
            pasted(&env, shell, &line),
            (format!("[~{}]", b(96)), String::new()),
            "{shell}"
        );
    }
}

#[test]
fn p5_walk_10_each_character_outside_the_plain_set_has_the_folder_line_quoted() {
    // The folder line shows a path as it is only where every character is
    // an ASCII letter or digit or one of `/._-+,:@%`, which no shell reads
    // as anything but itself inside a word; any other character has it
    // quoted. Among them `!`, which an interactive bash or zsh expands from
    // its history in a pasted line too (`cd /x/a!!` runs the command line
    // before it again), `~`, `=`, `#` and `^` (zsh), `{` and `}` (brace
    // expansion), a tab, the rest of ASCII's punctuation, its control
    // characters, DEL, and anything outside ASCII. Each character of ASCII
    // in turn, and six beyond it, in a name between two letters.
    let env = duscope_testkit::TestEnv::new();
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let shells: Vec<&str> = SHELLS
        .into_iter()
        .filter(|shell| Path::new(shell).exists())
        .collect();
    let plain = |c: char| {
        c.is_ascii_alphanumeric()
            || matches!(c, '/' | '.' | '_' | '-' | '+' | ',' | ':' | '@' | '%')
    };
    for c in "!~=#^{}\t \"'\\$`;|&<>()*?[]\x7f".chars() {
        assert!(!plain(c), "{c:?}");
    }
    // As drawn: a control character, or a bidi one, as its escape, and a
    // backslash doubled.
    let drawn = |c: char| {
        if c.is_control() || c == '\u{202e}' {
            format!("\\x{:02x}", u32::from(c))
        } else if c == '\\' {
            r"\\".to_owned()
        } else {
            c.to_string()
        }
    };
    let beyond = [
        '\u{e9}', '\u{a0}', '\u{430}', '\u{fffd}', '\u{85}', '\u{202e}',
    ];
    let mut quoted = 0;
    for c in (0..=0x7f_u8).map(char::from).chain(beyond) {
        let folder = format!("/t/a{c}b");
        let read = format!("/t/a{}b", drawn(c));
        let line = if plain(c) {
            read.clone()
        } else {
            quoted += 1;
            let spelled = match c {
                '\'' => r#"'"'"'"#.to_owned(),
                c => drawn(c),
            };
            format!("'/t/a{spelled}b'")
        };
        app.input(Input::NotShown(Path::new(&folder).join("x")));
        terminal
            .draw(|f| app.draw(f.area(), f.buffer_mut()))
            .unwrap();
        let key_row = row(terminal.backend().buffer(), 39);
        assert_eq!(
            key_row.trim_end(),
            format!(" not shown · folder {line}"),
            "{c:?}"
        );
        for shell in &shells {
            assert_eq!(
                pasted(&env, shell, &line),
                (format!("[{read}]"), String::new()),
                "{shell}: {c:?}"
            );
        }
    }
    // ASCII's 128 less its 62 letters and digits and the 9 above, and the
    // six beyond it.
    assert_eq!(quoted, 128 - 62 - 9 + beyond.len());
}

/// The folder line of a path cut to fit, in `glyphs` (whose mark of the
/// cut is `mark`): at 40 columns, and on the key row of the smallest
/// terminal the viewer draws (80 columns, 60 of them for the path). In
/// single quotes, the mark inside them, plain path or not; pasted, one
/// word, the mark as it is.
fn cut_folder_lines(glyphs: Glyphs, mark: &str) {
    let env = duscope_testkit::TestEnv::new();
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let shells: Vec<&str> = SHELLS
        .into_iter()
        .filter(|shell| Path::new(shell).exists())
        .collect();
    // Plain paths, each cut where a `/` follows the mark: `~/` is the home
    // folder to every shell.
    let plain_40 = "/Volumes/Backup/Users/alex/x/projects/duscope/target/debug/build1";
    let plain_60 = "/mnt/x/Volumes/Backup/Users/alex/projects/duscope/target/debug1";
    let quoted = "/Volumes/Backup/Users/alex/x/projects/it's a $(dir)/duscope/target/debug/build";
    // The folder, its line, and what a shell reads from that line.
    let at_40 = [
        (
            plain_40,
            format!("'{mark}/projects/duscope/target/debug/build1'"),
            format!("{mark}/projects/duscope/target/debug/build1"),
        ),
        (
            quoted,
            format!("'{mark}s a $(dir)/duscope/target/debug/build'"),
            format!("{mark}s a $(dir)/duscope/target/debug/build"),
        ),
    ];
    let at_60 = [
        (
            plain_60,
            format!("'{mark}/Volumes/Backup/Users/alex/projects/duscope/target/debug1'"),
            format!("{mark}/Volumes/Backup/Users/alex/projects/duscope/target/debug1"),
        ),
        (
            quoted,
            format!(r#"'{mark}x/x/projects/it'"'"'s a $(dir)/duscope/target/debug/build'"#),
            format!("{mark}x/x/projects/it's a $(dir)/duscope/target/debug/build"),
        ),
    ];
    let canvas = Canvas::new(40, 1, &mocha, glyphs);
    for (folder, line, _) in &at_40 {
        assert_eq!(folder_line(&canvas, folder, 40), *line, "{folder}");
    }
    let tree = mockup();
    let view = mockup_view(&tree);
    let mut app = App::new(
        &view,
        duscope_treemap::paint::PaintOpts {
            glyphs,
            ..opts(&mocha, &classes, ColorBy::Type)
        },
        Depth::TrueColor,
        Some(Path::new("/Users/alex")),
        status(&view),
        None,
    );
    let mut terminal = first_frame(&app, 80, 24);
    let word = if glyphs == Glyphs::Ascii {
        " not shown - folder "
    } else {
        " not shown · folder "
    };
    for (folder, line, _) in &at_60 {
        app.input(Input::NotShown(Path::new(folder).join("x")));
        terminal
            .draw(|f| app.draw(f.area(), f.buffer_mut()))
            .unwrap();
        let key_row = row(terminal.backend().buffer(), 23);
        assert_eq!(key_row.trim_end(), format!("{word}{line}"), "{folder}");
    }
    for (_, line, read) in at_40.iter().chain(&at_60) {
        for shell in &shells {
            assert_eq!(
                pasted(&env, shell, line),
                (format!("[{read}]"), String::new()),
                "{shell}: {line}"
            );
        }
    }
}

#[test]
fn p5_walk_10_without_utf_8_a_cut_folder_line_keeps_its_mark_inside_the_quotes() {
    // Without UTF-8 the cut's mark is `~`, which a shell reads at a word's
    // start as a home folder (`~/` the user's, `~+/` the working folder,
    // `~-/` the one before): a cut line is quoted, a plain path's too.
    cut_folder_lines(Glyphs::Ascii, "~");
}

#[test]
fn p5_walk_10_a_cut_folder_line_keeps_its_mark_inside_the_quotes() {
    // With UTF-8 the mark is `…`, which no shell reads; a cut line is
    // quoted all the same, one rule in both glyphs.
    cut_folder_lines(Glyphs::Unicode, "…");
}

#[test]
fn p5_cli_13_a_folder_line_holding_a_quote_parses_as_the_key_row_draws_it() {
    // The viewer draws every backslash doubled (`\\`), the folder line's
    // too, so the line spells a quote without one (`'"'"'`): the key row as
    // drawn, whole or cut, in both glyphs, is a line sh parses (`sh -n`),
    // and pasted it reads the folder, or the cut's mark and its end.
    let env = duscope_testkit::TestEnv::new();
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let a = "a".repeat(120);
    let b = "b".repeat(92);
    for (glyphs, word, mark) in [
        (Glyphs::Unicode, " not shown · folder ", "…"),
        (Glyphs::Ascii, " not shown - folder ", "~"),
    ] {
        let mut app = App::new(
            &view,
            duscope_treemap::paint::PaintOpts {
                glyphs,
                ..opts(&mocha, &classes, ColorBy::Type)
            },
            Depth::TrueColor,
            Some(Path::new("/Users/alex")),
            status(&view),
            None,
        );
        let mut terminal = first_frame(&app, 120, 40);
        // The folder and what sh reads from its line; the last one cut
        // right after the quote, its spelling the first thing after the
        // mark.
        for (folder, read) in [
            ("/tmp/it's".to_owned(), "/tmp/it's".to_owned()),
            (
                "/tmp/x';echo PWNED >&2;'".to_owned(),
                "/tmp/x';echo PWNED >&2;'".to_owned(),
            ),
            (format!("/d/{a}'{b}"), format!("{mark}'{b}")),
        ] {
            app.input(Input::NotShown(Path::new(&folder).join("x")));
            terminal
                .draw(|f| app.draw(f.area(), f.buffer_mut()))
                .unwrap();
            let key_row = row(terminal.backend().buffer(), 39);
            let line = key_row
                .trim_end()
                .strip_prefix(word)
                .unwrap_or_else(|| panic!("{key_row:?}"));
            assert!(line.contains(r#"'"'"'"#), "{line}");
            let parsed = std::process::Command::new("/bin/sh")
                .args(["-n", "-c", &format!("printf '[%s]' {line}")])
                .env_clear()
                .envs(env.vars())
                .env("PATH", "/usr/bin:/bin")
                .current_dir(env.work_dir())
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(
                parsed.status.success() && parsed.stderr.is_empty(),
                "{line}: {}",
                String::from_utf8_lossy(&parsed.stderr)
            );
            assert_eq!(
                pasted(&env, "/bin/sh", line),
                (format!("[{read}]"), String::new()),
                "{line}"
            );
        }
    }
}

#[test]
fn p4_tui_05_the_views_read_a_mask_and_the_zoom_root() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    // `/*.db` then `2`: the list keeps its Cache.db, the wal filtered out.
    for c in "/*.db".chars() {
        press(&mut app, &mut terminal, &char(c));
    }
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    press(&mut app, &mut terminal, &char('2'));
    let buf = terminal.backend().buffer();
    let table = map_text(buf);
    assert!(table.contains("Cache.db"), "{table}");
    assert!(!table.contains("Cache.db-wal"), "{table}");
    assert!(row(buf, 2).contains("filter: *.db"), "{}", row(buf, 2));
    // In the largest view the mask rules the files too.
    press(&mut app, &mut terminal, &char('3'));
    let table = map_text(terminal.backend().buffer());
    assert!(!table.contains("Cache.db-wal"), "{table}");
    let db = id_of(&view, "Caches/com.apple.Safari/Cache.db");
    press(&mut app, &mut terminal, &key(KeyCode::Down));
    assert_eq!(app.selected(), db, "the first of the files the mask keeps");
    // Esc clears the filter, which the tables were reading.
    press(&mut app, &mut terminal, &key(KeyCode::Esc));
    let table = map_text(terminal.backend().buffer());
    assert!(table.contains("Cache.db-wal"), "{table}");
    // The largest view and the types view read under the map's root.
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    press(&mut app, &mut terminal, &char('z'));
    let root = app.cursor().zoom().root();
    assert_ne!(root, 0);
    press(&mut app, &mut terminal, &char('3'));
    let buf = terminal.backend().buffer();
    let path = String::from_utf8_lossy(&view.path(root)).into_owned();
    assert!(row(buf, 2).contains(&path), "{}", row(buf, 2));
    press(&mut app, &mut terminal, &char('4'));
    assert!(row(terminal.backend().buffer(), 2).contains(&path));
}

#[test]
fn p4_tui_05_a_file_key_line_names_the_focus_and_the_sort() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let keys = |t: &Terminal<TestBackend>| row(t.backend().buffer(), 39);
    assert!(
        keys(&terminal).contains("⏎ open   ⌫ up   z zoom   ? help   q quit"),
        "{}",
        keys(&terminal)
    );
    press(&mut app, &mut terminal, &key(KeyCode::Tab));
    let text = keys(&terminal);
    assert!(text.contains("⇥ pane   s sort size"), "{text}");
    press(&mut app, &mut terminal, &char('s'));
    assert!(
        keys(&terminal).contains("s sort name"),
        "{}",
        keys(&terminal)
    );
    // The mode is drawn in the text colour.
    let buf = terminal.backend().buffer();
    let line = row(buf, 39);
    let at = line.find("name").unwrap();
    let x = u16::try_from(line[..at].chars().count()).unwrap();
    assert_eq!(buf[(x, 39)].fg, Shown::Rgb(0xcd, 0xd6, 0xf4));
    press(&mut app, &mut terminal, &key(KeyCode::Tab));
    assert!(
        keys(&terminal).contains("c color type"),
        "{}",
        keys(&terminal)
    );
    press(&mut app, &mut terminal, &key(KeyCode::Tab));
    press(&mut app, &mut terminal, &char('4'));
    assert!(keys(&terminal).contains("⏎ filter"), "{}", keys(&terminal));
}

#[test]
fn p4_tui_05_canvas_cut_left_keeps_the_end_of_a_path() {
    let mocha = Pack::named("mocha").unwrap();
    let canvas = Canvas::new(1, 1, &mocha, Glyphs::Unicode);
    assert_eq!(canvas.cut_left("short", 10), "short");
    assert_eq!(canvas.cut_left("/Users/alex/Cache.db", 10), "…/Cache.db");
    let canvas = Canvas::new(1, 1, &mocha, Glyphs::Ascii);
    assert_eq!(canvas.cut_left("/Users/alex/Cache.db", 10), "~/Cache.db");
}

#[test]
fn p4_tui_05_age_keeps_the_ramp_on_a_tree_with_real_times() {
    let json = r#"[1,2,{"progname":"ncdu"},[{"name":"/x"},
        {"name":"new.txt","asize":100,"dsize":100,"mtime":1000000},
        {"name":"old.txt","asize":100,"dsize":100,"mtime":100}]]"#;
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/x"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut paint = opts(&mocha, &classes, ColorBy::Age);
    paint.now = 1_000_000_000_000_000 + 86_400_000_000_000 / 2;
    let mut app = App::new(&view, paint, Depth::TrueColor, None, status(&view), None);
    let mut terminal = first_frame(&app, 120, 40);
    press(&mut app, &mut terminal, &char('c'));
    press(&mut app, &mut terminal, &char('c'));
    press(&mut app, &mut terminal, &char('c'));
    press(&mut app, &mut terminal, &char('c'));
    press(&mut app, &mut terminal, &char('c'));
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("by age"), "{text}");
    assert!(text.contains("< 1 day"), "{text}");
    let _ = writeln!(String::new(), "{text}");
}

/// The tables and the mask on T2 (a million entries), as the descend test
/// measures: each table's first frame, a mask's tiles read for the map,
/// and the keys that only repaint. Reported rather than asserted.
#[test]
#[ignore = "needs bench/.trees/T2 and the release binary; DUSCOPE_TEST_PLATFORM=1"]
fn p4_tui_05_the_tables_and_a_mask_on_t2() {
    use std::time::Instant;

    use duscope_core::rules::Classes;
    use duscope_testkit::TestEnv;

    use crate::cursor::tests::t2;

    let env = TestEnv::new();
    let Some(index) = t2(&env) else {
        return;
    };
    let (mocha, classes) = (Pack::named("mocha").unwrap(), Classes::vendored());
    let mut app = App::new(
        &index,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let mut terminal = first_frame(&app, 120, 40);
    let mut step = |what: &str, events: &[Event]| {
        let start = Instant::now();
        for event in events {
            press(&mut app, &mut terminal, event);
        }
        eprintln!("{what}: {} ms", start.elapsed().as_millis());
    };
    step("the list", &[char('2')]);
    step("the largest files", &[char('3')]);
    step("the classes", &[char('4')]);
    step("back to the map", &[char('1')]);
    let typed: Vec<Event> = "/*.txt"
        .chars()
        .map(char)
        .chain([key(KeyCode::Enter)])
        .collect();
    step("mask, its tiles read", &typed);
    step("the list, masked", &[char('2')]);
    step("the largest files, masked", &[char('3')]);
    step("back to the map", &[char('1')]);
    step("mask cleared", &[key(KeyCode::Esc)]);
    step("the colour mode, map and legend again", &[char('c')]);
    step("sort, one folder", &[char('s')]);
    step("the help", &[char('?')]);
}

/// A saved scan of the benchmark tree `name` (under `DUSCOPE_BENCH_TREES`,
/// as the nightly names its trees, else `bench/.trees`), as
/// [`crate::cursor::tests::t2`] makes T2's.
fn bench_index(env: &duscope_testkit::TestEnv, name: &str) -> Option<duscope_core::index::Index> {
    use duscope_core::index::Index;
    use duscope_core::query::index_files;

    if std::env::var_os("DUSCOPE_TEST_PLATFORM").is_none_or(|v| v != "1") {
        eprintln!("skipped: set DUSCOPE_TEST_PLATFORM=1");
        return None;
    }
    let trees = std::env::var_os("DUSCOPE_BENCH_TREES").map_or_else(
        || PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../bench/.trees"),
        PathBuf::from,
    );
    let tree = trees.join(name);
    let tree = std::fs::canonicalize(&tree).unwrap_or_else(|e| {
        panic!(
            "{name} is not built at {}: {e}: run `just bench build --trees {name}`",
            tree.display()
        )
    });
    let out = env
        .cmd()
        .arg("scan")
        .arg(&tree)
        .args(["--save", "--treemap", "never"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let files = index_files(&env.index_dir()).unwrap();
    Some(Index::open(&files[0].1).unwrap())
}

/// A folder of a million files, T3, as the T2 test measures: the frames
/// that sort it, move in it and mask it. Reported rather than asserted.
#[test]
#[ignore = "needs T3 (DUSCOPE_BENCH_TREES, else bench/.trees) and the release binary; DUSCOPE_TEST_PLATFORM=1"]
fn p4_tui_05_a_folder_of_a_million_files_on_t3() {
    use std::time::Instant;

    use duscope_core::rules::Classes;
    use duscope_testkit::TestEnv;

    let env = TestEnv::new();
    let Some(index) = bench_index(&env, "T3") else {
        return;
    };
    let (mocha, classes) = (Pack::named("mocha").unwrap(), Classes::vendored());
    let start = Instant::now();
    let mut app = App::new(
        &index,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let mut terminal = first_frame(&app, 120, 40);
    eprintln!("the first frame: {} ms", start.elapsed().as_millis());
    let mut step = |what: &str, events: &[Event]| {
        let start = Instant::now();
        for event in events {
            press(&mut app, &mut terminal, event);
        }
        eprintln!("{what}: {} ms", start.elapsed().as_millis());
    };
    // The map has no tiles (T3's files are empty): the siblings pane is
    // where the arrows move.
    step("the siblings pane focused", &[key(KeyCode::Tab)]);
    step("a move", &[key(KeyCode::Down)]);
    step("a move", &[key(KeyCode::Down)]);
    step("sort by name", &[char('s')]);
    step("a move", &[key(KeyCode::Down)]);
    step("sort by modified", &[char('s')]);
    step("a move", &[key(KeyCode::Down)]);
    step("sort by count", &[char('s')]);
    step("a move", &[key(KeyCode::Down)]);
    step("sort by size, kept", &[char('s')]);
    step("a page", &[key(KeyCode::PageDown)]);
    step("the last", &[char('G')]);
    step("the list", &[char('2')]);
    step("a move in the list", &[key(KeyCode::Down)]);
    step("the largest files", &[char('3')]);
    step("back to the map", &[char('1')]);
    let typed: Vec<Event> = "/*.nothing"
        .chars()
        .map(char)
        .chain([key(KeyCode::Enter)])
        .collect();
    step("a mask that keeps nothing", &typed);
    step("the list, masked", &[char('2')]);
    step("the largest files, masked", &[char('3')]);
    step("back to the map", &[char('1')]);
    step("mask cleared", &[key(KeyCode::Esc)]);
    step("a move", &[key(KeyCode::Up)]);
}

// P4-TUI-08: a wide folder's children are read once for the siblings pane
// and the moves and clicks that walk them, not once per frame or click.

/// A view of `view` that counts the reads of each entry through it, and
/// apart how many of them read a name.
struct PerEntry<'a> {
    view: &'a ArenaView<'a>,
    reads: RefCell<Vec<u32>>,
    names: std::cell::Cell<u32>,
}

impl<'a> PerEntry<'a> {
    fn new(view: &'a ArenaView<'a>) -> PerEntry<'a> {
        PerEntry {
            view,
            reads: RefCell::new(vec![0; usize::try_from(view.len()).unwrap()]),
            names: std::cell::Cell::new(0),
        }
    }

    /// The reads of each entry in `ids` since the last call: the reads in
    /// all, and how many entries were read more than once.
    fn take(&self, ids: std::ops::Range<u32>) -> (u32, usize) {
        let mut reads = self.reads.borrow_mut();
        let counts = &reads[ids.start as usize..ids.end as usize];
        let total = counts.iter().sum();
        let again = counts.iter().filter(|&&n| n > 1).count();
        reads.fill(0);
        (total, again)
    }

    fn note(&self, id: u32) {
        self.reads.borrow_mut()[usize::try_from(id).unwrap()] += 1;
    }
}

impl TreeView for PerEntry<'_> {
    fn len(&self) -> u32 {
        self.view.len()
    }
    fn node(&self, id: u32) -> duscope_core::query::Node {
        self.note(id);
        self.view.node(id)
    }
    fn root_path(&self) -> &Path {
        self.view.root_path()
    }
    fn full_attrs(&self) -> bool {
        self.view.full_attrs()
    }
    fn name(&self, id: u32) -> std::borrow::Cow<'_, [u8]> {
        self.note(id);
        self.names.set(self.names.get() + 1);
        self.view.name(id)
    }
}

/// A root holding a file larger than all the rest, `huge`, and a folder
/// `big/` of `n` files of different sizes, too many for a tile each: the
/// cursor starts on `huge`, and `big/`'s children are the ids after it.
fn wide(n: usize) -> (Arena, RollUp) {
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/wide"}"#);
    let _ = write!(json, r#",[{{"name":"big"}}"#);
    for i in 0..n {
        let size = (i * 7919 % 10_007 + 1) * 64;
        let _ = write!(
            json,
            r#",{{"name":"f{i:06}","asize":{size},"dsize":{size}}}"#
        );
    }
    let huge = n * 10_008 * 64;
    let _ = write!(json, r#"],{{"name":"huge","asize":{huge},"dsize":{huge}}}"#);
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

#[test]
fn p4_tui_08_ten_frames_in_a_wide_folder_read_its_children_once() {
    // A folder of 100,000: the first frame of its siblings pane reads them
    // once, and the nine moves along it read the rows they draw; were the
    // pane's list read for every frame, the ten would read each child ten
    // times.
    const N: u32 = 100_000;
    let tree = wide(N as usize);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/wide"));
    let reads = PerEntry::new(&view);
    let big = id_of(&view, "big");
    let children = big + 1..big + 1 + N;
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = App::new(
        &reads,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(app.selected(), id_of(&view, "huge"));
    // The cursor on a child of `big/`, no frame drawn of it yet.
    app.jump(big + 1);
    reads.take(children.clone());
    // Ten frames: the siblings pane focused, then nine moves along it.
    let mut events = vec![key(KeyCode::Tab)];
    events.extend(std::iter::repeat_n(key(KeyCode::Down), 9));
    let mut selected = Vec::new();
    for event in &events {
        assert_eq!(press(&mut app, &mut terminal, event), Flow::Redraw);
        selected.push(app.selected());
        let text = text_of(terminal.backend().buffer());
        // The pane lists `big/`'s children, with a `… n more` row.
        assert!(text.contains("in big ·"), "{text}");
        assert!(text.contains("■ … "), "{text}");
    }
    let (read, again) = reads.take(children);
    assert!(
        selected.iter().all(|&id| id > big && id <= big + N),
        "{selected:?}"
    );
    assert_eq!(
        selected.iter().collect::<HashSet<_>>().len(),
        10,
        "{selected:?}"
    );
    // Each once, and the rows drawn again: ten frames of at most a pane's
    // rows.
    assert!(read >= N, "{read} reads of {N} children");
    assert!(read <= N + 10 * 64, "{read} reads of {N} children");
    assert!(again <= 10 * 32, "{again} children read more than once");
}

#[test]
fn p4_tui_08_ten_clicks_on_a_wide_folders_pool_read_its_children_once() {
    use std::time::{Duration, Instant};

    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
    use duscope_treemap::paint::DrawnKind;

    use crate::layout::layout;

    // A click on the `+N small` tile of a folder of 100,000 selects the
    // largest of the children pooled there, found in the folder's list in
    // size order, which is read once: ten clicks read each child once, not
    // ten times.
    const N: u32 = 100_000;
    let tree = wide(N as usize);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/wide"));
    let reads = PerEntry::new(&view);
    let big = id_of(&view, "big");
    let children = big + 1..big + 1 + N;
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = App::new(
        &reads,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let (w, h) = (120, 40);
    let mut terminal = first_frame(&app, w, h);
    let map = app.map();
    let index = map
        .tiles()
        .iter()
        .position(|t| t.kind == DrawnKind::Small && t.id == big)
        .unwrap_or_else(|| panic!("no pool: {:?}", map.tiles()));
    let pool = map.tiles()[index].rect;
    let area = layout(w, h).map;
    let (x, y) = (
        area.x + pool.x + pool.w / 2,
        area.y + pool.y.midpoint(pool.y + pool.h) / 2,
    );
    // The largest child the pool holds, the first of equals.
    let pooled = (big + 1..=big + N)
        .filter(|&id| map.mark(&view, id) == crate::zoom::Mark::Tile(index))
        .min_by_key(|&id| (std::cmp::Reverse(view.node(id).allocated), id))
        .unwrap();
    reads.take(children.clone());
    let start = Instant::now();
    for i in 0..10 {
        let click = MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: x,
            row: y,
            modifiers: crossterm::event::KeyModifiers::NONE,
        };
        // A second apart: single clicks, never a double one.
        let flow = app.mouse(click, start + Duration::from_secs(i));
        assert_eq!(flow == Flow::Redraw, i == 0, "click {i}");
        if flow == Flow::Redraw {
            terminal
                .draw(|f| app.draw(f.area(), f.buffer_mut()))
                .unwrap();
        }
        assert_eq!(app.selected(), pooled, "click {i}");
    }
    let (read, _) = reads.take(children);
    // Once, for the list; then the tiles' own children the search passes
    // on each click, and the rows of the one frame drawn.
    let tiles = u32::try_from(map.tiles().len()).unwrap();
    assert!(read >= N, "{read} reads of {N} children");
    assert!(read <= N + 10 * tiles + 64, "{read} reads of {N} children");
}

/// The viewer of `view`, a [`wide`] tree, at 120×40 with the mask `glob`
/// on, and the `+N small` tile of `big/`: its index on the map and a cell
/// in it.
fn masked_pool<'a>(
    view: &'a ArenaView<'a>,
    pack: &'a Pack,
    classes: &'a duscope_core::rules::Classes,
    glob: &str,
) -> (App<'a>, Terminal<TestBackend>, usize, (u16, u16)) {
    use duscope_treemap::paint::DrawnKind;

    use crate::layout::layout;

    let (w, h) = (120, 40);
    let mut app = App::new(
        view,
        opts(pack, classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let mut terminal = first_frame(&app, w, h);
    press(&mut app, &mut terminal, &char('/'));
    for c in glob.chars() {
        press(&mut app, &mut terminal, &char(c));
    }
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    assert!(row(terminal.backend().buffer(), 2).contains(&format!("filter: {glob}")));
    let big = id_of(view, "big");
    let map = app.map();
    let index = map
        .tiles()
        .iter()
        .position(|t| t.kind == DrawnKind::Small && t.id == big)
        .unwrap_or_else(|| panic!("no pool: {:?}", map.tiles()));
    let pool = map.tiles()[index].rect;
    let area = layout(w, h).map;
    let cell = (
        area.x + pool.x + pool.w / 2,
        area.y + pool.y.midpoint(pool.y + pool.h) / 2,
    );
    (app, terminal, index, cell)
}

/// A left click at column `x`, row `y`.
fn left_click((x, y): (u16, u16)) -> crossterm::event::MouseEvent {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: x,
        row: y,
        modifiers: KeyModifiers::NONE,
    }
}

#[test]
fn p4_tui_08_a_click_on_a_pool_under_a_mask_lands_on_the_largest_it_keeps() {
    use std::cmp::Reverse;
    use std::time::Instant;

    use crate::zoom::Mark;

    // Under `/*[02468]` a click on the pool of `big/` lands on the largest
    // child pooled there whose name ends in an even digit, the first of
    // the pool's rows the siblings pane lists; the largest child pooled,
    // which the mask hides, is another.
    const N: u32 = 2_000;
    let tree = wide(N as usize);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/wide"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mut app, _terminal, index, cell) = masked_pool(&view, &mocha, &classes, "*[02468]");
    let big = id_of(&view, "big");
    let map = app.map();
    let largest = |keep: &dyn Fn(u32) -> bool| {
        (big + 1..=big + N)
            .filter(|&id| map.mark(&view, id) == Mark::Tile(index) && keep(id))
            .min_by_key(|&id| (Reverse(view.node(id).allocated), id))
            .unwrap()
    };
    let even = |id: u32| view.name(id).last().is_some_and(|&digit| digit % 2 == 0);
    let kept = largest(&even);
    assert_ne!(kept, largest(&|_| true), "the largest child pooled is kept");
    let before = app.selected();
    assert_eq!(app.mouse(left_click(cell), Instant::now()), Flow::Redraw);
    assert_eq!(
        app.selected(),
        kept,
        "{}, not {}",
        String::from_utf8_lossy(&view.name(app.selected())),
        String::from_utf8_lossy(&view.name(kept))
    );
    assert_ne!(app.selected(), before);
}

#[test]
fn p4_tui_08_a_click_on_a_pool_the_mask_hides_whole_moves_nowhere() {
    use std::time::Instant;

    use crate::mask::WALK_BUDGET;

    // `big/` holds more children than the largest files are ranked from,
    // none of which `/*.zip` keeps, so its pool is masked out: a click on
    // it lands on `big/`, the tile drawn under it, as on any tile the mask
    // hides, not on the largest child pooled.
    let n = WALK_BUDGET + 1_000;
    let tree = wide(n);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/wide"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mut app, terminal, _, cell) = masked_pool(&view, &mocha, &classes, "*.zip");
    // The pool is masked out.
    let base = Shown::Rgb(0x1e, 0x1e, 0x2e);
    assert_eq!(terminal.backend().buffer()[cell].bg, base, "the pool shows");
    let before = app.selected();
    assert_eq!(before, id_of(&view, "huge"));
    assert_eq!(app.mouse(left_click(cell), Instant::now()), Flow::Redraw);
    assert_eq!(app.selected(), id_of(&view, "big"));
}

// P4-TUI-09: the viewer opens on one pass over the scan.

/// A tree shaped as T2 is, many small folders deep: `fanout` folders in
/// each folder down to depth `depth`, each of those holding `files` files of
/// several classes and sizes.
fn nested(fanout: usize, depth: usize, files: usize) -> (Arena, RollUp) {
    fn folder(
        json: &mut String,
        at: usize,
        fanout: usize,
        depth: usize,
        files: usize,
        n: &mut usize,
    ) {
        const EXTS: [&str; 6] = ["rs", "mp4", "zip", "db", "pdf", "txt"];
        if at == depth {
            for f in 0..files {
                *n += 1;
                let size = (*n * 7919 % 10_007 + 1) * 64;
                let ext = EXTS[*n * 31 % EXTS.len()];
                let _ = write!(
                    json,
                    r#",{{"name":"f{f}.{ext}","asize":{size},"dsize":{size}}}"#
                );
            }
            return;
        }
        for d in 0..fanout {
            let _ = write!(json, r#",[{{"name":"d{d}"}}"#);
            folder(json, at + 1, fanout, depth, files, n);
            json.push(']');
        }
    }
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/nested"}"#);
    folder(&mut json, 0, fanout, depth, files, &mut 0);
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// Root tiles of equal size, which the folder legend ranks in id order:
/// `z.bin` before `d1` (a folder's files come before its folders), though
/// `d1` comes first by name.
fn tied() -> (Arena, RollUp) {
    let mut arena = import(
        br#"[1,2,{"progname":"ncdu"},[{"name":"/tied"},
            {"name":"z.bin","asize":4096,"dsize":4096},
            [{"name":"d0"},{"name":"x.mp4","asize":8192,"dsize":8192}],
            [{"name":"d1"},{"name":"y.db","asize":4096,"dsize":4096}]]]"#
            .as_slice(),
        Some(ImportFormat::Ncdu),
    )
    .unwrap()
    .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

#[test]
fn p4_tui_09_the_viewer_opens_on_one_pass_over_the_scan() {
    use duscope_core::query::children;
    use duscope_treemap::paint::DrawnKind;

    // The viewer's start reads each entry once, to classify it, which also
    // finds each folder's dominant classes and the legend's rows; its
    // first frame then reads the children of the folders the map opens to
    // lay them out, and what the panes show. Before, the legend read every
    // entry again, and the first frame walked each folder the map drew as
    // one tile, a deep subtree each here, for its colour.
    let tree = nested(6, 6, 2);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/nested"));
    let entries = view.len();
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    for color_by in [ColorBy::Type, ColorBy::Level, ColorBy::Age, ColorBy::Folder] {
        let reads = PerEntry::new(&view);
        let app = App::new(
            &reads,
            opts(&mocha, &classes, color_by.clone()),
            Depth::TrueColor,
            None,
            String::new(),
            None,
        );
        let nodes = |reads: &PerEntry<'_>| {
            let (all, _) = reads.take(0..entries);
            all - reads.names.replace(0)
        };
        // The pass, the root's children for the folder colours, and the
        // path down to the largest file.
        let start = nodes(&reads);
        assert!(
            (entries..=entries + 256).contains(&start),
            "{color_by:?}: {start} node reads to start, for {entries} entries"
        );
        let terminal = first_frame(&app, 120, 40);
        let frame = nodes(&reads);
        let text = text_of(terminal.backend().buffer());
        assert!(text.contains("d0"), "{text}");
        // What the frame lays out: the children of the root and of every
        // folder opened on the map; and a few reads for each tile and pane.
        let map = app.map();
        let opened: u32 = std::iter::once(0)
            .chain(map.tiles().iter().filter_map(|t| match t.kind {
                DrawnKind::Box { open: true } | DrawnKind::Gutter => Some(t.id),
                _ => None,
            }))
            .map(|id| u32::try_from(children(&view, &view.node(id)).count()).unwrap())
            .sum();
        let tiles = u32::try_from(map.tiles().len()).unwrap();
        assert!(
            frame <= opened + 4 * tiles + 256,
            "{color_by:?}: {frame} node reads for the first frame, {opened} children laid out, {tiles} tiles"
        );
    }
}

#[test]
fn p4_tui_09_zoomed_maps_painted_with_the_worked_classes_are_the_maps_walked() {
    use std::cell::RefCell;

    use duscope_core::query::{SizeKind, Subtree};
    use duscope_treemap::paint::{Drawn, classes_of, paint_viewer};
    use duscope_treemap::pixels::Picture;

    use crate::panes::{Context, ranks};

    // A zoomed map paints its folders with the dominant classes the one
    // pass found for the whole scan, read at the scan's ids (the map's
    // own plus its root's): every cell and tile of the map, and every
    // pixel and tile of the picture, is the one painted walking each
    // folder of the subtree for its colour. For each folder of two trees
    // that holds a folder, by either size, with and without `--pool-files`
    // and a `--depth` cap.
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mockup, nested) = (mockup(), nested(2, 3, 3));
    let views = [
        mockup_view(&mockup),
        ArenaView::new(&nested.0, &nested.1, PathBuf::from("/nested")),
    ];
    let cell = (2, 4);
    for view in &views {
        // Their maps paint a folder below their root.
        let folders: Vec<u32> = (1..view.len())
            .filter(|&id| {
                let node = view.node(id);
                node.is_dir() && node.files_end < node.last_id
            })
            .collect();
        assert!(folders.len() >= 6, "{folders:?}");
        for size in [SizeKind::Allocated, SizeKind::Apparent] {
            for (pool_files, depth) in [
                (false, None),
                (true, None),
                (false, Some(2)),
                (true, Some(1)),
            ] {
                let mut paint = opts(&mocha, &classes, ColorBy::Type);
                paint.size = size;
                paint.pool_files = pool_files;
                paint.depth = depth;
                let mut app = App::new(
                    view,
                    paint.clone(),
                    Depth::TrueColor,
                    None,
                    String::new(),
                    None,
                );
                app.draw_in_pixels_unencoded(cell);
                let mut terminal = first_frame(&app, 120, 40);
                let class_of = classes_of(view, &classes);
                let (dominant, ranks) = (RefCell::default(), ranks(view, &paint));
                let ctx = Context {
                    view,
                    opts: &paint,
                    class_of: &class_of,
                    dominant: &dominant,
                    ranks: &ranks,
                    root: "/",
                    root_parent: "/",
                };
                for &root in &folders {
                    let path = String::from_utf8_lossy(&view.path(root)).into_owned();
                    let what = format!("{path}, {size:?}, pool {pool_files}, depth {depth:?}");
                    app.jump(root);
                    press(&mut app, &mut terminal, &char('z'));
                    assert_eq!(app.zoom_root(), root, "{what}");
                    let map = app.map();
                    let (w, h) = (map.cells.width(), map.cells.height());
                    let sub = Subtree::new(view, root);
                    let sub_classes = classes_of(&sub, &classes);
                    let base = crate::zoom::base(&ctx, root);
                    let (cells, drawn) = paint_viewer(&sub, &paint, w, h, &sub_classes, base);
                    let at_root = |d: &Drawn| Drawn {
                        id: d.id + root,
                        parent: d.parent + root,
                        ..*d
                    };
                    assert!(map.cells == cells, "{what}: the map");
                    assert_eq!(
                        map.tiles(),
                        drawn.iter().map(at_root).collect::<Vec<_>>(),
                        "{what}: the map's tiles"
                    );
                    let shown = app.shown().unwrap();
                    let (picture, _) = shown.as_ref().as_ref().unwrap();
                    let walked =
                        Picture::draw(&sub, &paint, w, h, cell, Some(&sub_classes), base).unwrap();
                    assert!(picture.raster() == walked.raster(), "{what}: the picture");
                    assert_eq!(picture.tiles(), walked.tiles(), "{what}: the picture");
                    press(&mut app, &mut terminal, &char('Z'));
                    assert_eq!(app.zoom_root(), 0, "{what}");
                }
            }
        }
    }
}

#[test]
fn p4_tui_09_the_legend_tallied_in_the_pass_is_the_legend_read_alone() {
    use std::cell::RefCell;

    use duscope_treemap::paint::tile_color;

    use crate::panes::{Context, LegendRow, legend_label, legend_rows, ranks};

    // The legend the viewer opens with, tallied in the pass that classifies
    // the scan, is the one read entry by entry: each file's row its
    // `legend_label`, read up its path, in the colour the map gives its
    // tile (`tile_color`: of the file, or for `level` and `age` of the
    // folder the `--depth` cap draws it in), the bytes added in the order
    // rows first appear, the largest first; and so is what `c` and `p`
    // read again on their own. In every colour mode, with and without a
    // `--depth` cap.
    let ls = LsColors {
        executable: None,
        suffixes: vec![
            (".mp4".to_owned(), Color::Rgb(255, 0, 0)),
            (".db".to_owned(), Color::Rgb(0, 255, 0)),
        ],
    };
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mockup, nested, tied) = (mockup(), nested(4, 4, 3), tied());
    let views = [
        mockup_view(&mockup),
        ArenaView::new(&nested.0, &nested.1, PathBuf::from("/nested")),
        ArenaView::new(&tied.0, &tied.1, PathBuf::from("/tied")),
    ];
    assert_tied(&views[2]);
    for view in &views {
        for color_by in [
            ColorBy::Type,
            ColorBy::LsColors(ls.clone()),
            ColorBy::Level,
            ColorBy::Age,
            ColorBy::Folder,
        ] {
            for depth in [None, Some(1), Some(2)] {
                let mut paint = opts(&mocha, &classes, color_by.clone());
                paint.depth = depth;
                paint.now = 2_000_000_000 * 1_000_000_000;
                let app = App::new(
                    view,
                    paint.clone(),
                    Depth::TrueColor,
                    None,
                    String::new(),
                    None,
                );
                let class_of = duscope_treemap::paint::classes_of(view, &classes);
                let dominant = RefCell::default();
                let ranks = ranks(view, &paint);
                let ctx = Context {
                    view,
                    opts: &paint,
                    class_of: &class_of,
                    dominant: &dominant,
                    ranks: &ranks,
                    root: "/",
                    root_parent: "/",
                };
                let what = format!("{} {color_by:?} {depth:?}", view.root_path().display());
                let alone = legend_rows(&ctx);
                assert!(!alone.1.is_empty(), "{what}");
                assert_eq!(app.legend().0, alone.0, "{what}");
                if color_by == ColorBy::Folder {
                    // The root's tiles, not tallied: `legend_rows` gives
                    // the viewer's, and they are the root's children read
                    // alone (`root_tiles_read_alone`).
                    assert!(!paint.pool_files);
                    assert_eq!(*app.legend(), alone, "{what}");
                    let read = root_tiles_read_alone(view, &paint, &class_of);
                    assert!(read.len() > 1, "{what}: the root's tiles");
                    assert_eq!(alone.1, read, "{what}: the root's tiles, c and p's");
                    continue;
                }
                let mut read: Vec<LegendRow> = Vec::new();
                for node in (0..view.len())
                    .map(|id| view.node(id))
                    .filter(|n| !n.is_dir())
                {
                    let label = legend_label(&ctx, &node);
                    let mut shown = node;
                    while depth.is_some_and(|cap| shown.depth > cap.max(1)) {
                        shown = view.node(shown.parent);
                    }
                    let tile = match color_by {
                        ColorBy::Level | ColorBy::Age => shown,
                        _ => node,
                    };
                    let class = class_of[node.id as usize];
                    let color = tile_color(view, &paint, &tile, class, shown.depth, None);
                    let bytes = node.counted(paint.size);
                    match read.iter_mut().find(|row| row.label == label) {
                        Some(row) => {
                            assert_eq!(row.color, color, "{what}: {label}");
                            row.bytes += bytes;
                        }
                        None => read.push(LegendRow {
                            label,
                            bytes,
                            color,
                        }),
                    }
                }
                read.retain(|row| row.bytes > 0);
                read.sort_by_key(|row| std::cmp::Reverse(row.bytes));
                assert_eq!(app.legend().1, read, "{what}: the viewer's");
                assert_eq!(alone.1, read, "{what}: c and p's");
            }
        }
    }
}

/// The tie [`tied`] makes: `z.bin` and `d1` count the same bytes, by either
/// size.
fn assert_tied(view: &dyn TreeView) {
    use duscope_core::query::SizeKind;

    for size in [SizeKind::Allocated, SizeKind::Apparent] {
        let bytes = |name| root_tile_bytes(view, name, size);
        assert_eq!(bytes("z.bin"), bytes("d1"), "{size:?}");
    }
}

/// The bytes the root tile `name` of `view` counts by `size`.
fn root_tile_bytes(view: &dyn TreeView, name: &str, size: duscope_core::query::SizeKind) -> u64 {
    (1..view.len())
        .map(|id| view.node(id))
        .find(|n| n.parent == 0 && String::from_utf8_lossy(&view.name(n.id)) == name)
        .unwrap_or_else(|| panic!("no root tile {name}"))
        .counted(size)
}

/// The folder legend's rows read alone: the root's children, each its own
/// tile (no `--pool-files`), ranked by bytes as the map lays them out, ties
/// in id order, each in its rank's colour of the cycle, the empty ones left
/// out.
fn root_tiles_read_alone(
    view: &dyn TreeView,
    paint: &duscope_treemap::paint::PaintOpts<'_>,
    class_of: &[duscope_core::rules::Class],
) -> Vec<crate::panes::LegendRow> {
    let mut tiles: Vec<_> = (1..view.len())
        .map(|id| view.node(id))
        .filter(|n| n.parent == 0)
        .collect();
    tiles.sort_by_key(|n| std::cmp::Reverse(n.counted(paint.size)));
    tiles
        .iter()
        .enumerate()
        .map(|(rank, n)| crate::panes::LegendRow {
            label: String::from_utf8_lossy(&view.name(n.id)).into_owned(),
            bytes: n.counted(paint.size),
            color: duscope_treemap::paint::tile_color(
                view,
                paint,
                n,
                class_of[n.id as usize],
                1,
                Some(rank),
            ),
        })
        .filter(|row| row.bytes > 0)
        .collect()
}

/// A view of `view` that counts the entries and the names read through
/// it, and forwards the index's own queries (a folder's subfolders, the
/// saved scan) as they are.
struct Counted<'a> {
    view: &'a dyn TreeView,
    nodes: std::cell::Cell<u64>,
    names: std::cell::Cell<u64>,
}

impl Counted<'_> {
    /// The entries and the names read since the last call.
    fn take(&self) -> (u64, u64) {
        (self.nodes.replace(0), self.names.replace(0))
    }
}

impl TreeView for Counted<'_> {
    fn len(&self) -> u32 {
        self.view.len()
    }
    fn node(&self, id: u32) -> duscope_core::query::Node {
        self.nodes.set(self.nodes.get() + 1);
        self.view.node(id)
    }
    fn root_path(&self) -> &Path {
        self.view.root_path()
    }
    fn full_attrs(&self) -> bool {
        self.view.full_attrs()
    }
    fn name(&self, id: u32) -> std::borrow::Cow<'_, [u8]> {
        self.names.set(self.names.get() + 1);
        self.view.name(id)
    }
    fn child_dirs(&self, dir: u32) -> Vec<(u32, u32)> {
        self.view.child_dirs(dir)
    }
    fn as_index(&self) -> Option<(&duscope_core::index::Index, u32)> {
        self.view.as_index()
    }
}

/// The viewer's start on a saved scan of T2 (a million entries): the
/// entries it reads to open and to draw its first frame, and how long each
/// takes. Asserted for the reads, reported for the time.
#[test]
#[ignore = "needs bench/.trees/T2 and the release binary; DUSCOPE_TEST_PLATFORM=1, run by nightly-bench.yml"]
fn p4_tui_09_the_viewer_opens_on_one_pass_over_t2() {
    use std::time::Instant;

    use duscope_core::rules::Classes;
    use duscope_testkit::TestEnv;

    use crate::cursor::tests::t2;

    let env = TestEnv::new();
    let Some(index) = t2(&env) else {
        return;
    };
    let entries = u64::from(index.len());
    let counted = Counted {
        view: &index,
        nodes: std::cell::Cell::new(0),
        names: std::cell::Cell::new(0),
    };
    let (mocha, classes) = (Pack::named("mocha").unwrap(), Classes::vendored());
    let start = Instant::now();
    let app = App::new(
        &counted,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let opened = start.elapsed();
    let (nodes, names) = counted.take();
    let start = Instant::now();
    let _terminal = first_frame(&app, 120, 40);
    let drawn = start.elapsed();
    let (frame_nodes, frame_names) = counted.take();
    eprintln!(
        "T2, {entries} entries: the start read {nodes} entries and {names} names in {} ms; \
         the first frame {frame_nodes} entries and {frame_names} names in {} ms",
        opened.as_millis(),
        drawn.as_millis()
    );
    assert!(nodes <= entries + 1024, "{nodes} entries read to start");
    // 2,417 on macOS: the children of the folders the map opens, and a few
    // reads for each tile and pane. Four times that leaves room for a
    // layout that opens other folders; a walk of any one of T2's top-level
    // folders reads 37,200 entries or more.
    assert!(
        frame_nodes <= 10_000,
        "{frame_nodes} entries read for the first frame"
    );
}

// The colour modes, the packs and a resize paint the map again from what
// its layouts read, and the legend from the rows the opening pass tallied
// (`lscolors`' for `LS_COLORS` counted when that mode is first shown):
// none of them reads the scan again.

/// An `LS_COLORS` table for the tests below: a suffix, then an empty one,
/// which every name ends with and which wins over the first (the last
/// match does), then suffixes that win over it, one that cannot match (its
/// letters are not lowered), and an `ex=` colour.
fn ls_table() -> LsColors {
    let rgb = |r, g, b| Color::Rgb(r, g, b);
    LsColors {
        executable: Some(rgb(9, 9, 9)),
        suffixes: vec![
            (".rs".to_owned(), rgb(2, 2, 2)),
            (String::new(), rgb(1, 1, 1)),
            (".tar.gz".to_owned(), rgb(3, 3, 3)),
            (".MP4".to_owned(), rgb(4, 4, 4)),
            (".mp4".to_owned(), rgb(5, 5, 5)),
            (".db".to_owned(), rgb(6, 6, 6)),
        ],
    }
}

/// The keys `c` and `p` go through: `c` past every colour mode, `p` to the
/// next pack, and `c` past every mode in it.
fn c_and_p() -> Vec<char> {
    let mut keys = vec!['c'; 5];
    keys.push('p');
    keys.extend(['c'; 5]);
    keys.push('p');
    keys
}

/// The colour mode after `c` from `color_by`, as the viewer cycles them.
fn next_mode(color_by: &ColorBy, table: &LsColors) -> ColorBy {
    match color_by {
        ColorBy::Type => ColorBy::Folder,
        ColorBy::Folder => ColorBy::Level,
        ColorBy::Level => ColorBy::Age,
        ColorBy::Age => ColorBy::LsColors(table.clone()),
        ColorBy::LsColors(_) => ColorBy::Type,
    }
}

/// Whether the map `app` shows is the one painted reading the scan for
/// all of it, its children one by one, in the colours `paint` gives: its
/// cells and its tiles.
fn is_map_read_alone(
    app: &App<'_>,
    view: &dyn TreeView,
    paint: &duscope_treemap::paint::PaintOpts<'_>,
    labels: bool,
) -> bool {
    use std::collections::HashMap;

    use crate::panes::{Context, ranks};

    let shown = app.map();
    let class_of = duscope_treemap::paint::classes_of(view, paint.classes);
    let (dominant, ranks) = (RefCell::new(HashMap::new()), ranks(view, paint));
    let ctx = Context {
        view,
        opts: paint,
        class_of: &class_of,
        dominant: &dominant,
        ranks: &ranks,
        root: "/",
        root_parent: "/",
    };
    let (w, h) = (shown.cells.width(), shown.cells.height());
    let read = Map::paint(&ctx, shown.root(), w, h, labels);
    shown.cells == read.cells && shown.tiles() == read.tiles()
}

/// A root of `n` files that weigh nothing, as T3 is: the map pools them all.
fn weightless(n: usize) -> (Arena, RollUp) {
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/empty"}"#);
    for i in 0..n {
        let _ = write!(json, r#",{{"name":"e{i:06}","asize":0,"dsize":0}}"#);
    }
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

#[test]
fn p5_tui_01_c_and_p_read_no_more_than_a_frame_that_changes_nothing() {
    use duscope_core::query::children;

    // Each `c` and `p` frame reads what a second draw in the same state
    // reads (the rows the panes show), and the first `c` into `folder` the
    // names of the root's tiles besides, its legend's rows: before, each
    // read every entry again for the legend, and the children of every
    // folder the map opens to lay it out again. `LS_COLORS` is given as the viewer opens,
    // as the binary gives it, and the first `c` into `lscolors` counts its
    // rows, a pass over the scan, once.
    let tree = nested(6, 4, 3);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/nested"));
    let entries = u64::from(view.len());
    let root_children = u64::try_from(children(&view, &view.node(0)).count()).unwrap();
    let packs = [
        Pack::named("mocha").unwrap(),
        Pack::named("dracula").unwrap(),
    ];
    let classes = classes();
    let counted = Counted {
        view: &view,
        nodes: std::cell::Cell::new(0),
        names: std::cell::Cell::new(0),
    };
    let mut paint = opts(&packs[0], &classes, ColorBy::Type);
    paint.now = 2_000_000_000 * 1_000_000_000;
    let mut app = App::new(&counted, paint, Depth::TrueColor, None, String::new(), None);
    app.with_packs(&packs);
    app.with_ls_colors(ls_table());
    for (w, h) in [(120, 40), (80, 24)] {
        let mut terminal = first_frame(&app, w, h);
        let (mut folder_read, mut lscolors_read) = (false, false);
        for (i, c) in c_and_p().into_iter().enumerate() {
            counted.take();
            assert_eq!(press(&mut app, &mut terminal, &char(c)), Flow::Redraw);
            let (nodes, names) = counted.take();
            terminal
                .draw(|f| app.draw(f.area(), f.buffer_mut()))
                .unwrap();
            let (again_nodes, again_names) = counted.take();
            let into_folder = c == 'c' && app.legend().0 == "by top folder";
            let into_lscolors = c == 'c' && app.legend().0 == "by LS_COLORS";
            // The names of the root's tiles, read once for the folder
            // legend; the scan, read once for the `LS_COLORS` one.
            let (allowed, allowed_names) = if into_folder && !folder_read {
                folder_read = true;
                (0, root_children)
            } else if into_lscolors && !lscolors_read {
                lscolors_read = true;
                (entries, entries)
            } else {
                (0, 0)
            };
            let what = format!(
                "{w}x{h}, key {i} `{c}` ({}): {entries} entries",
                app.legend().0
            );
            assert!(
                nodes <= again_nodes + allowed,
                "{what}: {nodes} entries read, a frame that changes nothing reads {again_nodes}"
            );
            assert!(
                names <= again_names + allowed_names,
                "{what}: {names} names read, a frame that changes nothing reads {again_names}"
            );
        }
    }
}

/// `c` in `app`, then the frame it leaves drawn again: the entries and the
/// names each read, and the legend's title after it.
fn c_then_again(
    app: &mut App<'_>,
    terminal: &mut Terminal<TestBackend>,
    counted: &Counted<'_>,
) -> ((u64, u64), (u64, u64), &'static str) {
    counted.take();
    assert_eq!(press(app, terminal, &char('c')), Flow::Redraw);
    let read = counted.take();
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    (read, counted.take(), app.legend().0)
}

#[test]
fn p5_tui_01_lscolors_rows_are_counted_when_that_mode_is_first_shown() {
    // `LS_COLORS` given as the viewer opens, as the binary gives it, costs
    // the start nothing: it reads what a start without it reads. The first
    // `c` into `lscolors` counts the table's rows, a pass over the scan;
    // the next reads no more than a frame that changes nothing. Under
    // `--color-by lscolors` the pass the viewer opens with counts them.
    use duscope_core::query::children;

    let tree = nested(6, 4, 3);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/nested"));
    let entries = u64::from(view.len());
    let root_children = u64::try_from(children(&view, &view.node(0)).count()).unwrap();
    let (mocha, classes, table) = (Pack::named("mocha").unwrap(), classes(), ls_table());
    let counted = Counted {
        view: &view,
        nodes: std::cell::Cell::new(0),
        names: std::cell::Cell::new(0),
    };
    let start = |color_by: ColorBy, table: Option<&LsColors>| {
        let mut paint = opts(&mocha, &classes, color_by);
        paint.now = 2_000_000_000 * 1_000_000_000;
        let mut app = App::new(&counted, paint, Depth::TrueColor, None, String::new(), None);
        if let Some(table) = table {
            app.with_ls_colors(table.clone());
        }
        (app, counted.take())
    };
    for color_by in [ColorBy::Type, ColorBy::Folder, ColorBy::Level, ColorBy::Age] {
        let (_, without) = start(color_by.clone(), None);
        let (mut app, with) = start(color_by.clone(), Some(&table));
        assert_eq!(
            with, without,
            "{color_by:?}: a start with `LS_COLORS` reads what a start without it reads"
        );
        let mut terminal = first_frame(&app, 120, 40);
        let mut shown = 0;
        for i in 0..10 {
            let ((nodes, names), (again_nodes, again_names), title) =
                c_then_again(&mut app, &mut terminal, &counted);
            if title != "by LS_COLORS" {
                continue;
            }
            shown += 1;
            let what = format!("{color_by:?}, `c` {i}, `lscolors` shown {shown}");
            // The first time, one pass over the scan; then nothing new.
            let allowed = if shown == 1 { entries } else { 0 };
            assert!(
                shown > 1 || nodes >= entries,
                "{what}: {nodes} entries read"
            );
            assert!(
                nodes <= again_nodes + allowed && names <= again_names + allowed,
                "{what}: {nodes} entries and {names} names read, a frame that changes \
                 nothing reads {again_nodes} and {again_names}"
            );
        }
        assert_eq!(shown, 2, "{color_by:?}");
    }
    // Opened in `lscolors`: the pass the viewer opens with counts its rows,
    // reading each file's name for them, and `c` round to it again reads
    // no more than a frame that changes nothing.
    let (_, without) = start(ColorBy::Type, None);
    let (mut app, (nodes, names)) = start(ColorBy::LsColors(table.clone()), Some(&table));
    assert_eq!(nodes, without.0, "opened in `lscolors`: one pass");
    assert!(
        names <= without.1 + entries,
        "opened in `lscolors`: {names} names read"
    );
    let mut terminal = first_frame(&app, 120, 40);
    for i in 0..5 {
        let ((nodes, names), (again_nodes, again_names), title) =
            c_then_again(&mut app, &mut terminal, &counted);
        // The names of the root's tiles, read once for the folder legend.
        let allowed_names = if title == "by top folder" {
            root_children
        } else {
            0
        };
        assert!(
            nodes <= again_nodes && names <= again_names + allowed_names,
            "opened in `lscolors`, `c` {i} ({title}): {nodes} entries and {names} names read"
        );
    }
    assert_eq!(app.legend().0, "by LS_COLORS");
}

#[test]
fn p5_tui_01_the_first_c_into_folder_reads_no_child_of_the_root_again() {
    // `folder`'s rows are the root's tiles with bytes, which the pass the
    // viewer opens with notes: the first `c` into `folder` reads their
    // names alone, so on a root of 20,000 files that weigh nothing (as T3
    // is) no more than a frame that changes nothing reads, where it read
    // every child of the root again; and the next, the same. With and
    // without `--pool-files`.
    const N: usize = 20_000;
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let tree = weightless(N);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/empty"));
    let counted = Counted {
        view: &view,
        nodes: std::cell::Cell::new(0),
        names: std::cell::Cell::new(0),
    };
    for pool_files in [false, true] {
        let mut paint = opts(&mocha, &classes, ColorBy::Type);
        paint.pool_files = pool_files;
        let mut app = App::new(&counted, paint, Depth::TrueColor, None, String::new(), None);
        let mut terminal = first_frame(&app, 120, 40);
        let mut shown = 0;
        for i in 0..10 {
            let ((nodes, names), (again_nodes, again_names), title) =
                c_then_again(&mut app, &mut terminal, &counted);
            if title != "by top folder" {
                continue;
            }
            shown += 1;
            assert!(
                nodes <= again_nodes && names <= again_names,
                "pool {pool_files}, `c` {i}, `folder` shown {shown}: {nodes} entries and \
                 {names} names read, a frame that changes nothing reads {again_nodes} and \
                 {again_names}"
            );
        }
        assert!(
            shown >= 2,
            "pool {pool_files}: `folder` shown {shown} times"
        );
    }
}

// Each mode and pack, against a viewer opened so and against the entries read one by one.
#[allow(clippy::too_many_lines)]
#[test]
fn p5_tui_01_the_legend_after_c_and_p_is_the_legend_read_alone() {
    use std::cell::RefCell;

    use duscope_treemap::paint::tile_color;

    use crate::panes::{Context, LegendRow, legend_key, legend_rows, ranks};

    // After each `c` and `p` the legend is the one a viewer opened in that
    // mode and pack shows, and the one read entry by entry: each file's
    // row its key (`legend_key`, `LS_COLORS`' suffixes tried one by one),
    // in the colour the map gives its tile, the largest first; `folder`'s
    // the root's tiles read alone. With and without a `--depth` cap, and
    // with and without `--pool-files`.
    let packs = [
        Pack::named("mocha").unwrap(),
        Pack::named("dracula").unwrap(),
    ];
    let (classes, table) = (classes(), ls_table());
    let (nested, tied) = (nested(4, 3, 3), tied());
    let views = [
        ArenaView::new(&nested.0, &nested.1, PathBuf::from("/nested")),
        ArenaView::new(&tied.0, &tied.1, PathBuf::from("/tied")),
    ];
    for view in &views {
        for (depth, pool_files) in [
            (None, false),
            (None, true),
            (Some(2), false),
            (Some(2), true),
        ] {
            let opened = |pack: usize, color_by: ColorBy| {
                let mut paint = opts(&packs[pack], &classes, color_by);
                paint.depth = depth;
                paint.pool_files = pool_files;
                paint.now = 2_000_000_000 * 1_000_000_000;
                paint
            };
            let mut app = App::new(
                view,
                opened(0, ColorBy::Type),
                Depth::TrueColor,
                None,
                String::new(),
                None,
            );
            app.with_packs(&packs);
            app.with_ls_colors(table.clone());
            let (mut color_by, mut pack) = (ColorBy::Type, 0);
            for (i, c) in c_and_p().into_iter().enumerate() {
                let _ = app.on(&char(c));
                if c == 'c' {
                    color_by = next_mode(&color_by, &table);
                } else {
                    pack = (pack + 1) % packs.len();
                }
                let paint = opened(pack, color_by.clone());
                let what = format!(
                    "{} {depth:?} pool {pool_files} key {i} `{c}`: {color_by:?} in {}",
                    view.root_path().display(),
                    packs[pack].name
                );
                let mut fresh = App::new(
                    view,
                    paint.clone(),
                    Depth::TrueColor,
                    None,
                    String::new(),
                    None,
                );
                fresh.with_ls_colors(table.clone());
                assert_eq!(app.legend(), fresh.legend(), "{what}: the viewer opened so");
                let class_of = duscope_treemap::paint::classes_of(view, &classes);
                let (dominant, ranks) = (RefCell::default(), ranks(view, &paint));
                let ctx = Context {
                    view,
                    opts: &paint,
                    class_of: &class_of,
                    dominant: &dominant,
                    ranks: &ranks,
                    root: "/",
                    root_parent: "/",
                };
                assert_eq!(*app.legend(), legend_rows(&ctx), "{what}: read alone");
                if color_by == ColorBy::Folder {
                    continue;
                }
                let mut read: Vec<(crate::panes::LegendKey, LegendRow)> = Vec::new();
                for node in (0..view.len())
                    .map(|id| view.node(id))
                    .filter(|n| !n.is_dir())
                {
                    let key = legend_key(&ctx, &node);
                    let mut shown = node;
                    while depth.is_some_and(|cap| shown.depth > cap) {
                        shown = view.node(shown.parent);
                    }
                    let tile = match color_by {
                        ColorBy::Level | ColorBy::Age => shown,
                        _ => node,
                    };
                    let class = class_of[node.id as usize];
                    let color = tile_color(view, &paint, &tile, class, shown.depth, None);
                    let bytes = node.counted(paint.size);
                    match read.iter_mut().find(|row| row.0 == key) {
                        Some(row) => {
                            assert_eq!(row.1.color, color, "{what}: {key:?}");
                            row.1.bytes += bytes;
                        }
                        None => read.push((
                            key,
                            LegendRow {
                                label: String::new(),
                                bytes,
                                color,
                            },
                        )),
                    }
                }
                read.retain(|row| row.1.bytes > 0);
                read.sort_by_key(|row| std::cmp::Reverse(row.1.bytes));
                let shown: Vec<(u64, Color)> =
                    app.legend().1.iter().map(|r| (r.bytes, r.color)).collect();
                let read: Vec<(u64, Color)> = read.iter().map(|r| (r.1.bytes, r.1.color)).collect();
                assert_eq!(shown, read, "{what}: entry by entry");
            }
        }
    }
}

#[test]
fn p5_tui_01_the_map_after_c_and_p_is_the_map_of_a_viewer_opened_so() {
    // After each `c` and `p`, painted from what the layouts read before,
    // the map is the one painted reading the scan for all of it, and the
    // screen the one a viewer opened in that mode and pack draws, cell for
    // cell but the key line (where `p` names the pack). At 80×24 and
    // 120×40, with and without `--pool-files` and `t`'s labels, and zoomed
    // to a folder.
    let packs = [
        Pack::named("mocha").unwrap(),
        Pack::named("dracula").unwrap(),
    ];
    let (classes, table) = (classes(), ls_table());
    let tree = nested(4, 3, 3);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/nested"));
    let without_key_line = |terminal: &Terminal<TestBackend>| {
        let text = text_of(terminal.backend().buffer());
        let buffer = terminal.backend().buffer();
        let h = buffer.area.height;
        let cells: Vec<_> = (0..h - 1)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].clone())
            .collect();
        (text, cells)
    };
    for (w, h) in [(80, 24), (120, 40)] {
        for (pool_files, labels, zoomed) in [
            (false, false, false),
            (true, true, false),
            (false, true, true),
        ] {
            let opened = |pack: usize, color_by: ColorBy| {
                let mut paint = opts(&packs[pack], &classes, color_by);
                paint.pool_files = pool_files;
                paint.now = 2_000_000_000 * 1_000_000_000;
                paint
            };
            let mut app = App::new(
                &view,
                opened(0, ColorBy::Type),
                Depth::TrueColor,
                None,
                String::new(),
                None,
            );
            app.with_packs(&packs);
            app.with_ls_colors(table.clone());
            let mut terminal = first_frame(&app, w, h);
            let set_up = |app: &mut App<'_>, terminal: &mut Terminal<TestBackend>| {
                if labels {
                    press(app, terminal, &char('t'));
                }
                if zoomed {
                    press(app, terminal, &char('z'));
                    assert_ne!(app.cursor().zoom().root(), 0);
                }
            };
            set_up(&mut app, &mut terminal);
            let (mut color_by, mut pack) = (ColorBy::Type, 0);
            for (i, c) in c_and_p().into_iter().enumerate() {
                press(&mut app, &mut terminal, &char(c));
                if c == 'c' {
                    color_by = next_mode(&color_by, &table);
                } else {
                    pack = (pack + 1) % packs.len();
                }
                let mut fresh = App::new(
                    &view,
                    opened(pack, color_by.clone()),
                    Depth::TrueColor,
                    None,
                    String::new(),
                    None,
                );
                fresh.with_ls_colors(table.clone());
                let mut drawn = first_frame(&fresh, w, h);
                set_up(&mut fresh, &mut drawn);
                assert!(
                    is_map_read_alone(&app, &view, &opened(pack, color_by.clone()), labels),
                    "{w}x{h} pool {pool_files} labels {labels} zoomed {zoomed}, key {i} `{c}`: \
                     {color_by:?} in {}: the map read alone",
                    packs[pack].name
                );
                let (got, got_cells) = without_key_line(&terminal);
                let (want, want_cells) = without_key_line(&drawn);
                assert!(
                    got_cells == want_cells,
                    "{w}x{h} pool {pool_files} labels {labels} zoomed {zoomed}, key {i} `{c}`: \
                     {color_by:?} in {}\n{got}\nwanted\n{want}",
                    packs[pack].name
                );
            }
        }
    }
}

#[test]
fn p5_tui_01_a_second_resize_reads_no_entry_it_read_before() {
    use duscope_core::query::children;

    // A resize lays the map out again from the children its layouts read
    // before: the second resize reads what a frame that changes nothing
    // reads, where it read every child of the folder the map opens again,
    // and draws the map painted reading the scan for all of it, and the
    // screen a viewer opened at that size draws. A folder of 20,000 files
    // beside a larger file, and a root of 20,000 files that weigh nothing
    // (as T3 is), all pooled; with and without `t`'s labels, which name
    // the pool `+20000 small`.
    const N: usize = 20_000;
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (wide, weightless) = (wide(N), weightless(N));
    let views = [
        ArenaView::new(&wide.0, &wide.1, PathBuf::from("/wide")),
        ArenaView::new(&weightless.0, &weightless.1, PathBuf::from("/empty")),
    ];
    for (view, labels) in views.iter().flat_map(|v| [(v, false), (v, true)]) {
        let counted = Counted {
            view,
            nodes: std::cell::Cell::new(0),
            names: std::cell::Cell::new(0),
        };
        let biggest = (0..view.len())
            .filter(|&id| view.node(id).is_dir())
            .map(|id| children(view, &view.node(id)).count())
            .max()
            .unwrap();
        assert!(biggest >= N, "{}", view.root_path().display());
        let viewer = |view| {
            App::new(
                view,
                opts(&mocha, &classes, ColorBy::Type),
                Depth::TrueColor,
                None,
                String::new(),
                None,
            )
        };
        let mut app = viewer(&counted);
        let mut terminal = first_frame(&app, 120, 40);
        if labels {
            press(&mut app, &mut terminal, &char('t'));
        }
        for (round, (w, h)) in [(100, 30), (120, 40), (100, 30)].into_iter().enumerate() {
            counted.take();
            assert_eq!(app.on(&Event::Resize(w, h)), Flow::Redraw);
            let terminal = first_frame(&app, w, h);
            let (nodes, names) = counted.take();
            let _ = first_frame(&app, w, h);
            let (again_nodes, again_names) = counted.take();
            let what = format!(
                "{} labels {labels} at {w}x{h}, resize {round}",
                view.root_path().display()
            );
            let mut fresh = viewer(view);
            let mut drawn = first_frame(&fresh, w, h);
            if labels {
                press(&mut fresh, &mut drawn, &char('t'));
            }
            let paint = opts(&mocha, &classes, ColorBy::Type);
            assert!(
                is_map_read_alone(&app, view, &paint, labels),
                "{what}: the map read alone"
            );
            assert_eq!(
                text_of(terminal.backend().buffer()),
                text_of(drawn.backend().buffer()),
                "{what}"
            );
            assert!(
                terminal.backend().buffer() == drawn.backend().buffer(),
                "{what}: the cells"
            );
            if round == 0 {
                continue;
            }
            assert!(
                nodes <= again_nodes && names <= again_names,
                "{what}: {nodes} entries and {names} names read, a frame that changes nothing \
                 reads {again_nodes} and {again_names}; the largest folder holds {biggest}"
            );
        }
    }
}

// ------------------------------------------------------------ P5-TUI-04

/// Row `y` of `canvas` as text.
fn canvas_row(canvas: &Canvas<'_>, y: u16) -> String {
    (0..canvas.cells.width())
        .filter_map(|x| canvas.cells.get(x, y).map(|c| c.ch))
        .filter(|&c| c != '\0')
        .collect()
}

#[test]
fn p5_tui_04_the_list_titles_its_time_column_and_sort_newest() {
    use crate::panes::minute;
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    // The list of com.apple.Safari: its time column is the newest change
    // under each row (the envelope's `max_mtime`), titled so, in UTC with
    // its zone.
    let mut terminal = play(&mut app, 120, 40, &[char('2')]);
    let buf = terminal.backend().buffer();
    let text = text_of(buf);
    let (rule_y, _) = (0..40)
        .map(|y| (y, row(buf, y)))
        .find(|(_, r)| r.contains("═╪═"))
        .unwrap_or_else(|| panic!("no rule:\n{text}"));
    // The map pane's columns, the right column left out.
    let head: String = row(buf, rule_y - 1).chars().take(84).collect();
    assert!(head.contains("│ newest "), "{head}");
    assert!(!head.contains("modified"), "{head}");
    let webkit = view.node(id_of(&view, "Caches/com.apple.Safari/WebKitCache"));
    let newest = minute(webkit.max_mtime_ns);
    assert!(newest.ends_with('Z'), "{newest}");
    assert!(
        (0..40)
            .map(|y| row(buf, y))
            .any(|r| r.contains("WebKitCache/") && r.contains(&format!("│ {newest}"))),
        "{text}"
    );
    // `s` twice: by newest, in the list's title, the siblings' and the key
    // line.
    press(&mut app, &mut terminal, &char('s'));
    press(&mut app, &mut terminal, &char('s'));
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("· by newest"), "{text}");
    assert!(text.contains("by newest · in "), "{text}");
    assert!(text.contains("s sort newest"), "{text}");
}

#[test]
fn p5_tui_04_the_list_keeps_its_time_column_while_the_name_has_14_columns() {
    use crate::mark::{Freed, Marks};
    use crate::panes::{Context, ranks};
    use crate::views::{Rows, Sort, Viewing, list};
    use duscope_treemap::paint::classes_of;
    use ratatui_core::layout::Rect;
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let opts = opts(&mocha, &classes, ColorBy::Type);
    let class_of = classes_of(&view, &classes);
    let ranks = ranks(&view, &opts);
    let dominant = RefCell::default();
    let ctx = Context {
        view: &view,
        opts: &opts,
        class_of: &class_of,
        dominant: &dominant,
        ranks: &ranks,
        root: "~/Library",
        root_parent: "~",
    };
    let (rows, marks, freed) = (Rows::default(), Marks::default(), Freed::default());
    let viewing = Viewing {
        sort: Sort::default(),
        mask: None,
        filter: None,
        rows: &rows,
        marks: &marks,
        freed: &freed,
    };
    let selected = id_of(&view, "Caches/com.apple.Safari/Cache.db-wal");
    // The name column takes what the size, share, files and time columns
    // and their separators leave (57 columns); the time goes where the
    // name would have fewer than 14.
    for (inside, time) in [(90, true), (71, true), (70, false), (60, false)] {
        let w = inside + 2;
        let mut canvas = Canvas::new(w, 12, &mocha, Glyphs::Unicode);
        list::draw(
            &mut canvas,
            Rect::new(0, 0, w, 12),
            &ctx,
            &viewing,
            selected,
            0,
        );
        let head = canvas_row(&canvas, 1);
        assert_eq!(head.contains("│ newest"), time, "{inside}: {head}");
        if time {
            // The border, the name's column and the space ahead of the
            // separator's `│`: the name has at least 14 columns.
            let name = head.chars().skip(1).take_while(|&c| c != '│').count() - 1;
            assert!(name >= 14, "{inside}: {head}");
            // The first row, the selection's, ends in its time whole.
            let first = canvas_row(&canvas, 3);
            let newest = crate::panes::minute(view.node(selected).max_mtime_ns);
            assert!(first.ends_with(&format!(" {newest}│")), "{inside}: {first}");
        }
    }
    // At 71 the name has exactly 14.
    let mut canvas = Canvas::new(73, 12, &mocha, Glyphs::Unicode);
    list::draw(
        &mut canvas,
        Rect::new(0, 0, 73, 12),
        &ctx,
        &viewing,
        selected,
        0,
    );
    let head = canvas_row(&canvas, 1);
    assert_eq!(head.chars().nth(1 + 14 + 1), Some('│'), "{head}");
}

#[test]
fn p5_tui_04_help_draws_its_second_column_in_a_short_pane() {
    use crate::views::help;
    use ratatui_core::layout::Rect;
    let mocha = Pack::named("mocha").unwrap();
    let per = help::rows_per_column();
    // A pane whose inside holds 5 rows, fewer than a column's 13: each
    // column shows its first 5.
    let (w, h) = (80u16, 7u16);
    let inside = usize::from(h - 2);
    assert!(inside < per);
    let mut canvas = Canvas::new(w, h, &mocha, Glyphs::Unicode);
    help::draw(&mut canvas, Rect::new(0, 0, w, h), false);
    let half = usize::from(w / 2);
    for dy in 0..inside {
        let line = canvas_row(&canvas, u16::try_from(dy).unwrap() + 1);
        let left: String = line.chars().skip(1).take(half - 1).collect();
        let right: String = line.chars().skip(half).take(half - 1).collect();
        for (cell, binding) in [(left, ALL[dy]), (right, ALL[per + dy])] {
            let expected = format!("{:<11} {}", binding.keys(false), binding.what);
            assert_eq!(
                cell.trim_end().trim_end_matches('│').trim_end(),
                expected,
                "row {dy}: {line}"
            );
        }
    }
}

/// A chain of `levels` folders of 20-byte names under `/deep`, and at its
/// bottom a folder of `files` files of sizes and times that follow
/// neither their names nor each other.
fn deep_folder(levels: usize, files: usize) -> (Arena, RollUp) {
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/deep"}"#);
    let name = "d".repeat(20);
    for _ in 0..levels {
        let _ = write!(json, r#",[{{"name":"{name}"}}"#);
    }
    for i in 0..files {
        let size = (i * 7919 % 10_007 + 1) * 64;
        let mtime = 1_000_000 + i * 104_729 % 99_991;
        let _ = write!(
            json,
            r#",{{"name":"f{i:06}","asize":{size},"dsize":{size},"mtime":{mtime}}}"#
        );
    }
    json.push_str(&"]".repeat(levels));
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// P5-SEC-19: sorted by name, newest and count, the folder of 1,000
/// files at the bottom of a chain of 100 folders reads fewer than four
/// names for each of its entries, not a path of 101 names for each: the
/// viewer sorts a folder's entries by their names.
#[test]
fn p5_sec_19_a_sort_of_a_deep_folder_reads_its_entries_names_not_their_paths() {
    // A folder of 1,000 at the bottom of a chain of 100: sorted by name,
    // time or count, its entries are ordered by their names, which below
    // one folder order them as their paths do, not by a path of 101 names
    // for each.
    const LEVELS: usize = 100;
    const N: usize = 1_000;
    let tree = deep_folder(LEVELS, N);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/deep"));
    let reads = PerEntry::new(&view);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = App::new(
        &reads,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let mut terminal = first_frame(&app, 120, 40);
    let bottom = (0..view.len())
        .find(|&id| &*view.name(id) == b"f000000")
        .unwrap();
    app.jump(bottom);
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Tab)),
        Flow::Redraw
    );
    for sort in ["name", "newest", "count"] {
        reads.names.set(0);
        assert_eq!(
            press(&mut app, &mut terminal, &char('s')),
            Flow::Redraw,
            "{sort}"
        );
        let text = text_of(terminal.backend().buffer());
        assert!(text.contains(&format!("s sort {sort}")), "{text}");
        let names = reads.names.get();
        eprintln!("by {sort}: {names} names read");
        assert!(
            (names as usize) < 4 * N,
            "by {sort}: {names} names read for {N} entries"
        );
    }
}

/// A scan under `/scan` of `tops`: each a folder holding one file, or with
/// no file name a file of its own at the root; names as bytes, sizes in
/// MiB.
fn tops(tops: &[(&[u8], Option<&str>, u64)]) -> (Arena, RollUp) {
    let mib = 1u64 << 20;
    let mut json = br#"[1,2,{"progname":"ncdu"},[{"name":"/scan"}"#.to_vec();
    for &(name, file, size) in tops {
        let size = size * mib;
        let entry = |name: &[u8]| {
            let mut out = br#"{"name":""#.to_vec();
            out.extend_from_slice(name);
            out.extend_from_slice(format!(r#"","asize":{size},"dsize":{size}}}"#).as_bytes());
            out
        };
        json.push(b',');
        match file {
            Some(file) => {
                json.extend_from_slice(br#"[{"name":""#);
                json.extend_from_slice(name);
                json.extend_from_slice(br#""},"#);
                json.extend(entry(file.as_bytes()));
                json.push(b']');
            }
            None => json.extend(entry(name)),
        }
    }
    json.extend_from_slice(b"]]");
    let mut arena = import(json.as_slice(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// `⏎` on legend row `row` of a viewer of `view` painted with `paint`, at
/// 120×40: the filter's text, and the names the largest view then lists.
fn legend_kept(
    view: &ArenaView<'_>,
    paint: &duscope_treemap::paint::PaintOpts<'_>,
    row: usize,
) -> (Option<String>, String) {
    let mut app = App::new(
        view,
        paint.clone(),
        Depth::TrueColor,
        None,
        status(view),
        None,
    );
    let mut terminal = first_frame(&app, 120, 40);
    for _ in 0..2 {
        press(&mut app, &mut terminal, &key(KeyCode::Tab));
    }
    for _ in 0..row {
        press(&mut app, &mut terminal, &key(KeyCode::Down));
    }
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    assert_eq!(press(&mut app, &mut terminal, &char('3')), Flow::Redraw);
    (app.filter.clone(), map_text(terminal.backend().buffer()))
}

#[test]
fn p5_tui_02_enter_on_a_legend_row_keeps_what_the_row_stands_for_not_its_text() {
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    // Under `--color-by folder --pool-files` a top folder named `files`
    // beside the root's files, which the legend pools in a row of their
    // own: each row keeps its own files alone.
    let tree = tops(&[
        (b"files", Some("inner.bin"), 40),
        (b"docs", Some("d.pdf"), 25),
        (b"a.txt", None, 20),
        (b"b.txt", None, 10),
    ]);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/scan"));
    let mut paint = opts(&mocha, &classes, ColorBy::Folder);
    paint.pool_files = true;
    let app = App::new(
        &view,
        paint.clone(),
        Depth::TrueColor,
        None,
        status(&view),
        None,
    );
    let labels: Vec<&str> = app.legend().1.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["files", "files ./", "docs"]);
    let names = ["inner.bin", "d.pdf", "a.txt", "b.txt"];
    for (row, (label, kept)) in [
        ("files", &["inner.bin"][..]),
        ("files ./", &["a.txt", "b.txt"][..]),
        ("docs", &["d.pdf"][..]),
    ]
    .into_iter()
    .enumerate()
    {
        let (filter, listed) = legend_kept(&view, &paint, row);
        assert_eq!(filter.as_deref(), Some(format!("folder: {label}").as_str()));
        for name in names {
            assert_eq!(
                listed.contains(name),
                kept.contains(&name),
                "row {label}: {name} in\n{listed}"
            );
        }
    }

    // Two top folders whose names read the same once made UTF-8 (APFS
    // refuses such names; a scan from elsewhere can hold them): two rows of
    // one label, each keeping its own folder's file.
    let tree = tops(&[
        (b"a\xff", Some("one.bin"), 40),
        (b"a\xfe", Some("two.bin"), 25),
    ]);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/scan"));
    let paint = opts(&mocha, &classes, ColorBy::Folder);
    let app = App::new(
        &view,
        paint.clone(),
        Depth::TrueColor,
        None,
        status(&view),
        None,
    );
    let labels: Vec<&str> = app.legend().1.iter().map(|r| r.label.as_str()).collect();
    assert_eq!(labels, ["a\u{fffd}", "a\u{fffd}"]);
    for (row, kept, gone) in [(0, "one.bin", "two.bin"), (1, "two.bin", "one.bin")] {
        let (_, listed) = legend_kept(&view, &paint, row);
        assert!(listed.contains(kept), "row {row}: {kept} in\n{listed}");
        assert!(!listed.contains(gone), "row {row}: {gone} in\n{listed}");
    }
}

#[test]
fn p5_tui_02_a_legend_key_holds_the_files_its_row_counts() {
    use crate::panes::{Context, keyed_rows, legend_key, ranks};

    // In every colour mode, with and without a `--depth` cap and pooled
    // files, a row's key holds a file, read alone, exactly when the file
    // counts under that row; every file counts under one row.
    let ls = LsColors {
        executable: Some(Color::Rgb(1, 2, 3)),
        suffixes: vec![
            (".mp4".to_owned(), Color::Rgb(255, 0, 0)),
            (".db".to_owned(), Color::Rgb(0, 255, 0)),
            ("b.db".to_owned(), Color::Rgb(0, 0, 255)),
        ],
    };
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mockup, flat) = (
        mockup(),
        tops(&[
            (b"files", Some("inner.bin"), 40),
            (b"docs", Some("d.pdf"), 25),
            (b"a.txt", None, 20),
            (b"b.txt", None, 10),
        ]),
    );
    let views = [
        mockup_view(&mockup),
        ArenaView::new(&flat.0, &flat.1, PathBuf::from("/scan")),
    ];
    for view in &views {
        let class_of = duscope_treemap::paint::classes_of(view, &classes);
        for color_by in [
            ColorBy::Type,
            ColorBy::LsColors(ls.clone()),
            ColorBy::Level,
            ColorBy::Age,
            ColorBy::Folder,
        ] {
            for (depth, pool_files) in [(None, false), (Some(1), false), (None, true)] {
                let mut paint = opts(&mocha, &classes, color_by.clone());
                paint.depth = depth;
                paint.pool_files = pool_files;
                paint.now = 2_000_000_000 * 1_000_000_000;
                let dominant = RefCell::default();
                let ranks = ranks(view, &paint);
                let ctx = Context {
                    view,
                    opts: &paint,
                    class_of: &class_of,
                    dominant: &dominant,
                    ranks: &ranks,
                    root: "/",
                    root_parent: "/",
                };
                let what = format!(
                    "{} {color_by:?} {depth:?} {pool_files}",
                    view.root_path().display()
                );
                let (_, rows) = keyed_rows(&ctx);
                for node in (0..view.len()).map(|id| view.node(id)) {
                    let own = (!node.is_dir()).then(|| legend_key(&ctx, &node));
                    let holding: Vec<_> = rows
                        .iter()
                        .filter(|(key, _)| key.holds(&ctx, &node))
                        .collect();
                    for (key, row) in &rows {
                        assert_eq!(
                            key.holds(&ctx, &node),
                            own.as_ref() == Some(key),
                            "{what}: {} under {}",
                            String::from_utf8_lossy(&view.path(node.id)),
                            row.label
                        );
                    }
                    if !node.is_dir() && node.counted(paint.size) > 0 {
                        assert_eq!(holding.len(), 1, "{what}: {}", node.id);
                    }
                }
            }
        }
    }
}

#[test]
fn p5_tui_02_a_reload_keeps_a_folder_row_s_filter_on_that_folder() {
    use crate::mask::Mask;
    use crate::panes::{Context, keyed_rows, ranks};

    // A reload whose sizes move the ranks keeps a folder row's filter on
    // that folder: the key is its name, not its place.
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let before = tops(&[
        (b"files", Some("inner.bin"), 40),
        (b"docs", Some("d.pdf"), 25),
    ]);
    let after = tops(&[
        (b"files", Some("inner.bin"), 10),
        (b"docs", Some("d.pdf"), 25),
    ]);
    let paint = opts(&mocha, &classes, ColorBy::Folder);
    let dominant = RefCell::default();
    let mut mask = None;
    for tree in [&before, &after] {
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/scan"));
        let class_of = duscope_treemap::paint::classes_of(&view, &classes);
        let ranks = ranks(&view, &paint);
        let ctx = Context {
            view: &view,
            opts: &paint,
            class_of: &class_of,
            dominant: &dominant,
            ranks: &ranks,
            root: "/",
            root_parent: "/",
        };
        let mask = mask.get_or_insert_with(|| {
            let (_, rows) = keyed_rows(&ctx);
            assert_eq!(rows[0].1.label, "files");
            Mask::legend(rows[0].0.clone())
        });
        let kept: Vec<Vec<u8>> = (0..view.len())
            .map(|id| view.node(id))
            .filter(|node| mask.keeps(&ctx, node))
            .map(|node| view.name(node.id).into_owned())
            .collect();
        assert_eq!(kept, [b"inner.bin".to_vec()]);
        *mask = mask.fresh();
    }
}

#[test]
fn p5_tui_03_after_the_filter_s_frame_a_climb_reads_no_more_than_unfiltered() {
    // Folders in folders four deep, as T2's are: a climb from the bottom to
    // the top and back, its lists all built afresh, once with no filter and
    // once under a glob that keeps nothing. The filter's own frame reads the
    // scan once; after it no frame of the climb reads more entries than the
    // same frame with no filter: what the filter keeps is not worked out
    // again for any list, however much lies below its rows.
    let tree = nested(8, 4, 6);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/nested"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let climb = |filtered: bool| {
        let reads = Reads::new(&view);
        let mut app = App::new(
            &reads,
            opts(&mocha, &classes, ColorBy::Type),
            Depth::TrueColor,
            None,
            String::new(),
            None,
        );
        let mut terminal = first_frame(&app, 120, 40);
        for _ in 0..3 {
            press(&mut app, &mut terminal, &key(KeyCode::Enter));
        }
        for c in "/*.zzz".chars() {
            press(&mut app, &mut terminal, &char(c));
        }
        reads.take();
        press(&mut app, &mut terminal, &key(KeyCode::Enter));
        let (filter, _) = reads.take();
        if !filtered {
            // `Esc` clears the filter, and the lists built so far go with
            // it, as they go when a filter is set.
            press(&mut app, &mut terminal, &key(KeyCode::Esc));
        }
        reads.take();
        let mut frames = Vec::new();
        for code in [KeyCode::Backspace; 3]
            .into_iter()
            .chain([KeyCode::Enter; 3])
        {
            assert_eq!(press(&mut app, &mut terminal, &key(code)), Flow::Redraw);
            frames.push((app.selected(), reads.take().0));
        }
        (filter, frames)
    };
    let (_, plain) = climb(false);
    let (filter, masked) = climb(true);
    let entries = usize::try_from(view.len()).unwrap();
    assert!(filter <= 3 * entries, "the filter's frame read {filter}");
    for (i, (masked, plain)) in masked.iter().zip(&plain).enumerate() {
        assert_eq!(masked.0, plain.0, "frame {i}: the cursor differs");
        assert!(
            masked.1 <= plain.1,
            "frame {i}: {} read under the filter, {} with none ({entries} entries)",
            masked.1,
            plain.1
        );
    }
}

/// Root `/v`: `top.bin`, and four folders `d0`..`d3`, each of four files
/// and a folder `deep`; the one `.zip` is `d{zip_at}/deep/x.zip`.
fn zip_tree(zip_at: usize) -> (Arena, RollUp) {
    let file = |name: &str, kib: u64| {
        format!(
            r#",{{"name":"{name}","asize":{0},"dsize":{0}}}"#,
            kib * 1024
        )
    };
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/v"}"#);
    json.push_str(&file("top.bin", 900));
    for d in 0..4u64 {
        let _ = write!(json, r#",[{{"name":"d{d}"}}"#);
        for (i, ext) in (0u64..).zip(["pdf", "txt", "mp4", "rs"]) {
            json.push_str(&file(&format!("f{i}.{ext}"), (d + 1) * 100 + i * 37));
        }
        json.push_str(r#",[{"name":"deep"}"#);
        let name = if usize::try_from(d).unwrap() == zip_at {
            "x.zip"
        } else {
            "x.bin"
        };
        json.push_str(&file(name, 300 + d * 11));
        json.push_str(&file("y.db", 120));
        json.push_str("]]");
    }
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// `/`, `glob` and `⏎`, each a frame.
fn set_filter(app: &mut App<'_>, terminal: &mut Terminal<TestBackend>, glob: &str) {
    for c in format!("/{glob}").chars() {
        press(app, terminal, &char(c));
    }
    press(app, terminal, &key(KeyCode::Enter));
}

/// The rows where two screens differ in any cell, symbol or colour, the
/// rows holding `skip` left out.
fn differing_rows(a: &Buffer, b: &Buffer, skip: &str) -> Vec<String> {
    assert_eq!(a.area, b.area);
    let mut out = Vec::new();
    for y in 0..a.area.height {
        if row(a, y).contains(skip) || row(b, y).contains(skip) {
            continue;
        }
        if (0..a.area.width).any(|x| a[(x, y)] != b[(x, y)]) {
            out.push(format!("row {y}:\n  {}\n  {}", row(a, y), row(b, y)));
        }
    }
    out
}

/// A viewer of `view` on `tab`, zoomed into the folder under the cursor
/// or not, with the filter `*.zip` set.
fn filtered<'a>(
    view: &'a ArenaView<'a>,
    pack: &'a Pack,
    classes: &'a duscope_core::rules::Classes,
    tab: char,
    zoomed: bool,
) -> (App<'a>, Terminal<TestBackend>) {
    let mut app = viewer(view, pack, classes);
    let mut terminal = first_frame(&app, 120, 40);
    press(&mut app, &mut terminal, &char(tab));
    if zoomed {
        press(&mut app, &mut terminal, &char('z'));
    }
    set_filter(&mut app, &mut terminal, "*.zip");
    (app, terminal)
}

#[test]
fn p5_tui_03_a_reload_under_a_filter_shows_the_new_scan_s_verdicts() {
    // A reload keeps the filter and gets a new scan, its ids laid out
    // anew: the `.zip` moves from `d1` to `d2`. Under the filter kept, the
    // map and the list, zoomed or not, are what a viewer that set the
    // filter on the new scan shows, and not what the old scan showed.
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (before, after) = (zip_tree(1), zip_tree(2));
    let old = ArenaView::new(&before.0, &before.1, PathBuf::from("/v"));
    let new = ArenaView::new(&after.0, &after.1, PathBuf::from("/v"));
    for tab in ['1', '2'] {
        for zoomed in [false, true] {
            let (mut app, _) = filtered(&old, &mocha, &classes, tab, zoomed);
            let carried = app.carry();
            let mut app = viewer(&new, &mocha, &classes);
            app.restore(carried);
            let reloaded = first_frame(&app, 120, 40);
            let (_, set) = filtered(&new, &mocha, &classes, tab, zoomed);
            let (_, was) = filtered(&old, &mocha, &classes, tab, zoomed);
            let (reloaded, set, was) = (
                reloaded.backend().buffer(),
                set.backend().buffer(),
                was.backend().buffer(),
            );
            let apart = differing_rows(reloaded, set, "rescanned");
            assert!(
                apart.is_empty(),
                "view {tab}, zoomed {zoomed}: {}",
                apart.join("\n")
            );
            assert!(
                !differing_rows(was, set, "rescanned").is_empty(),
                "view {tab}, zoomed {zoomed}: the two scans show alike"
            );
        }
    }
}

// P5-TUI-05: the lists weigh an entry as the map and `tree` do.

/// What the panes read of a scan, worked out as the viewer does.
struct Read<'a> {
    view: &'a dyn TreeView,
    opts: duscope_treemap::paint::PaintOpts<'a>,
    class_of: Vec<duscope_core::rules::Class>,
    dominant: RefCell<std::collections::HashMap<u32, duscope_treemap::paint::Dominant>>,
    ranks: crate::panes::Ranks,
    rows: crate::views::Rows,
    marks: crate::mark::Marks,
    freed: crate::mark::Freed,
}

impl<'a> Read<'a> {
    fn new(
        view: &'a dyn TreeView,
        pack: &'a Pack,
        classes: &'a duscope_core::rules::Classes,
        size: duscope_core::query::SizeKind,
    ) -> Read<'a> {
        let opts = duscope_treemap::paint::PaintOpts {
            size,
            ..opts(pack, classes, ColorBy::Type)
        };
        Read {
            view,
            class_of: duscope_treemap::paint::classes_of(view, classes),
            dominant: RefCell::default(),
            ranks: crate::panes::ranks(view, &opts),
            opts,
            rows: crate::views::Rows::default(),
            marks: crate::mark::Marks::default(),
            freed: crate::mark::Freed::default(),
        }
    }

    fn ctx(&self) -> crate::panes::Context<'_> {
        crate::panes::Context {
            view: self.view,
            opts: &self.opts,
            class_of: &self.class_of,
            dominant: &self.dominant,
            ranks: &self.ranks,
            root: "/v",
            root_parent: "/",
        }
    }

    fn viewing(&self) -> crate::views::Viewing<'_> {
        crate::views::Viewing {
            sort: crate::views::Sort::Size,
            mask: None,
            filter: None,
            rows: &self.rows,
            marks: &self.marks,
            freed: &self.freed,
        }
    }

    /// The names of `dir`'s children as the list orders them.
    fn names(&self, dir: u32) -> Vec<String> {
        self.viewing()
            .children(&self.ctx(), dir)
            .iter()
            .map(|&id| String::from_utf8_lossy(&self.view.name(id)).into_owned())
            .collect()
    }

    /// The list of `dir` as drawn, every row: each name and its share's
    /// percentage.
    fn list(&self, dir: u32) -> Vec<(String, f64)> {
        let count = u16::try_from(self.names(dir).len()).unwrap();
        let mut canvas = Canvas::new(100, count + 4, self.opts.pack, Glyphs::Unicode);
        let pane = ratatui_core::layout::Rect::new(0, 0, 100, count + 4);
        crate::views::list::draw(&mut canvas, pane, &self.ctx(), &self.viewing(), dir, dir);
        let rows: Vec<String> = (0..count + 4).map(|y| canvas_row(&canvas, y)).collect();
        crate::panes::tests::listed(&rows, 0, 100)
            .into_iter()
            .map(|(name, _, share)| (name, share.parse().unwrap()))
            .collect()
    }

    /// The percentage the selected pane gives on `label` for `id`.
    fn selected(&self, id: u32, label: &str) -> f64 {
        let mut canvas = Canvas::new(60, 10, self.opts.pack, Glyphs::Unicode);
        let area = ratatui_core::layout::Rect::new(0, 0, 60, 10);
        crate::panes::selected(&mut canvas, area, &self.ctx(), id);
        let row = (0..10)
            .map(|y| canvas_row(&canvas, y))
            .find(|row| row.starts_with(label))
            .unwrap();
        let (value, _) = row.split_once('%').unwrap();
        value.split(' ').next_back().unwrap().parse().unwrap()
    }
}

/// The children of `dir` as `tree` lists them: each name, as the list
/// writes it, its share of `dir` and its share of the whole scan.
fn tree_rows_of(
    view: &dyn TreeView,
    dir: u32,
    size: duscope_core::query::SizeKind,
) -> Vec<(String, f64, f64)> {
    use duscope_core::query::{Subtree, TreeQuery, tree};
    let depth = view.node(dir).depth;
    let of = |view: &dyn TreeView, depth: u32| {
        let q = TreeQuery {
            depth: Some(depth),
            size,
            ..TreeQuery::default()
        };
        tree(view, &q).entries
    };
    let whole: std::collections::HashMap<String, f64> = of(view, depth + 1)
        .into_iter()
        .map(|row| (row.path, row.pct_of_root))
        .collect();
    of(&Subtree::new(view, dir), 1)
        .into_iter()
        .skip(1)
        .map(|row| {
            let slash = if row.kind == "dir" { "/" } else { "" };
            (
                format!("{}{slash}", row.name),
                row.pct_of_parent,
                whole[&row.path],
            )
        })
        .collect()
}

#[test]
fn p5_tui_05_equal_entries_stand_as_tree_has_them() {
    use crate::panes::tests::{exported, file, folder};
    use duscope_core::query::SizeKind;
    // `f.bin` and the folder `d/` weigh 64 KiB each; the later links `b`
    // and `z`, the empty file `m` and the empty folders `a/` and `n/`
    // nothing. Equals go by their names, files and folders alike.
    let kids = file("top", 1024, Some(1))
        + &file("two", 1024, Some(2))
        + &file("f.bin", 64, None)
        + &file("m", 0, None)
        + &folder("d", &file("x", 64, None))
        + &folder("a", "")
        + &folder("n", "")
        + &folder(
            "zz",
            &(file("b", 1024, Some(1)) + &file("z", 1024, Some(2))),
        );
    let tree = exported("/v", &kids);
    let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/v"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let read = Read::new(&view, &mocha, &classes, SizeKind::Allocated);
    let names = ["top", "two", "d", "f.bin", "a", "m", "n", "zz"];
    assert_eq!(read.names(0), names);
    let given: Vec<String> = tree_rows_of(&view, 0, SizeKind::Allocated)
        .into_iter()
        .map(|(name, ..)| name.trim_end_matches('/').to_owned())
        .collect();
    assert_eq!(given, names);
    // Two later links, and the folder that holds them among the empty ones.
    assert_eq!(read.names(id_of(&view, "zz")), ["b", "z"]);
    // `⏎` into the folder goes to the first of them.
    let largest = |dir| crate::path::largest_child(&view, dir, SizeKind::Allocated);
    assert_eq!(largest(id_of(&view, "zz")), Some(id_of(&view, "zz/b")));
    assert_eq!(
        crate::path::siblings(&view, 0, SizeKind::Allocated),
        *read.viewing().children(&read.ctx(), 0)
    );
}

#[test]
fn p5_tui_05_a_root_that_is_an_uncharged_file_has_the_shares_tree_gives() {
    use crate::panes::tests::{child, cloned, links};
    use duscope_core::query::{SizeKind, Subtree, TreeQuery, tree};
    // A view of `b.bin` alone, its bytes charged at `a.bin`: all of itself,
    // and nothing of what the scan counts.
    let scanned = links();
    let scan = cloned(&scanned);
    let view = Subtree::new(&scan, child(&scan, "b.bin"));
    let rows = tree(&view, &TreeQuery::default()).entries;
    let given = (rows[0].pct_of_parent, rows[0].pct_of_root);
    assert_eq!(given, (100.0, 0.0));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let read = Read::new(&view, &mocha, &classes, SizeKind::Allocated);
    assert_eq!(
        (read.selected(0, "parent"), read.selected(0, "scan")),
        given
    );
}

#[test]
fn p5_tui_05_a_folder_among_tied_files_is_placed_by_a_few_names() {
    use crate::panes::tests::{exported, file, folder};
    use duscope_core::query::SizeKind;
    // Files that all tie at nothing and two folders that do too: each
    // folder is placed by the names a search reads, not by every file's.
    // Then one file among folders.
    const N: usize = 50_000;
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let files: String = (0..N).map(|i| file(&format!("e{i:05}"), 0, None)).collect();
    let folders: String = (0..N).map(|i| folder(&format!("e{i:05}"), "")).collect();
    for (kids, placed) in [
        (
            files.clone() + &folder("e25000-", "") + &folder("a", ""),
            [("a", 0), ("e25000-", 25_002)],
        ),
        (
            folders + &file("e25000-", 0, None) + &file("a", 0, None),
            [("a", 0), ("e25000-", 25_002)],
        ),
        (files, [("e00000", 0), ("e25000", 25_000)]),
    ] {
        let tree = exported("/v", &kids);
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/v"));
        let reads = PerEntry::new(&view);
        let read = Read::new(&reads, &mocha, &classes, SizeKind::Allocated);
        reads.names.set(0);
        let listed = read.viewing().children(&read.ctx(), 0);
        let names = reads.names.replace(0);
        for (name, at) in placed {
            assert_eq!(view.name(listed[at]).as_ref(), name.as_bytes());
        }
        assert_eq!(listed.len(), view.len() as usize - 1);
        assert!(names <= 80, "{names} names read");
        // Going down into it: the same entry, by two names at most.
        let down = crate::path::largest_child(&reads, 0, SizeKind::Allocated);
        assert_eq!(down, Some(listed[0]));
        assert!(reads.names.get() <= 2, "{} names read", reads.names.get());
    }
}

#[test]
fn p5_tui_05_the_largest_view_gives_the_shares_top_files_gives() {
    use crate::panes::tests::{cloned, links, listed, shown};
    use duscope_core::query::{SizeKind, TopQuery, top};
    let tree = links();
    let view = cloned(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    for (size, expected) in [
        (
            SizeKind::Allocated,
            [("a", 80), ("b", 0), ("d", 0), ("c", 20)],
        ),
        (
            SizeKind::Apparent,
            [("a", 44), ("b", 0), ("d", 44), ("c", 11)],
        ),
    ] {
        let given: Vec<(String, String)> = top(
            &view,
            &TopQuery {
                files: true,
                size,
                ..TopQuery::default()
            },
        )
        .entries
        .into_iter()
        .map(|row| (row.name, format!("{:.0}", row.pct_of_root)))
        .collect();
        let expected: Vec<(String, String)> = expected
            .iter()
            .map(|(name, pct)| (format!("{name}.bin"), pct.to_string()))
            .collect();
        assert_eq!(given, expected, "{size:?}");
        let opts = duscope_treemap::paint::PaintOpts {
            size,
            ..opts(&mocha, &classes, ColorBy::Type)
        };
        let mut app = shown(&view, opts, Depth::TrueColor);
        let terminal = play(&mut app, 160, 45, &[char('3')]);
        let buf = terminal.backend().buffer();
        let rows: Vec<String> = (0..45).map(|y| row(buf, y)).collect();
        let shares: Vec<(String, String)> = listed(&rows, 0, 114)
            .into_iter()
            .map(|(name, _, share)| (name, share))
            .collect();
        assert_eq!(shares, given, "{size:?}\n{rows:#?}");
    }
}

/// An entry of a random folder: a file of some KiB, a clone of another
/// file, a link of one of three inodes, or a folder.
#[derive(Debug, Clone)]
enum Kid {
    File(u64),
    Clone(u64),
    Link(usize),
    Folder(Vec<(char, Kid)>),
}

/// The KiB of each inode [`Kid::Link`] names.
const INODES: [u64; 3] = [1, 3, 40];

fn kids_strategy() -> impl proptest::strategy::Strategy<Value = Vec<(char, Kid)>> {
    use proptest::prelude::*;
    // Few sizes and few first letters: ties, and files and folders that
    // interleave by name.
    let letter = || prop::char::range('a', 'e');
    let leaf = prop_oneof![
        3 => (0u64..4).prop_map(Kid::File),
        1 => (5u64..5_000).prop_map(Kid::File),
        1 => (1u64..4).prop_map(Kid::Clone),
        2 => (0usize..3).prop_map(Kid::Link),
    ];
    let kid = leaf.prop_recursive(3, 60, 8, move |inner| {
        prop::collection::vec((letter(), inner), 0..8).prop_map(Kid::Folder)
    });
    prop::collection::vec((letter(), kid), 1..12)
}

/// How many links of `inode` there are among `kids` and below them.
fn links_of(kids: &[(char, Kid)], inode: usize) -> usize {
    kids.iter()
        .map(|(_, kid)| match kid {
            Kid::Link(of) => usize::from(*of == inode),
            Kid::Folder(kids) => links_of(kids, inode),
            Kid::File(_) | Kid::Clone(_) => 0,
        })
        .sum()
}

/// `kids` as ncdu's export writes them, `links` the links of each inode;
/// a clone's name ends in `.clone`.
fn written(kids: &[(char, Kid)], links: [usize; 3]) -> String {
    use crate::panes::tests::{file, folder};
    kids.iter()
        .enumerate()
        .map(|(i, (letter, kid))| match kid {
            Kid::File(kib) => file(&format!("{letter}{i}"), *kib, None),
            Kid::Clone(kib) => file(&format!("{letter}{i}.clone"), *kib, None),
            Kid::Link(inode) => {
                let bytes = INODES[*inode] << 10;
                format!(
                    r#",{{"name":"{letter}{i}","asize":{bytes},"dsize":{bytes},"ino":{},"nlink":{}}}"#,
                    inode + 1,
                    links[*inode]
                )
            }
            Kid::Folder(kids) => folder(&format!("{letter}{i}"), &written(kids, links)),
        })
        .collect()
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(128))]

    /// In every folder of a random tree with hard links, clones and ties,
    /// the list holds `tree`'s rows in `tree`'s order with its shares,
    /// which add up to at most the folder, and the way down is its first
    /// row.
    #[test]
    fn p5_tui_05_every_folder_s_list_is_what_tree_gives(
        kids in kids_strategy(),
        apparent in proptest::prelude::any::<bool>(),
    ) {
        use crate::panes::tests::{Clones, exported};
        use duscope_core::query::SizeKind;
        use proptest::prelude::*;
        let size = if apparent { SizeKind::Apparent } else { SizeKind::Allocated };
        let links = [0, 1, 2].map(|inode| links_of(&kids, inode));
        let tree = exported("/v", &written(&kids, links));
        let view = ArenaView::new(&tree.0, &tree.1, PathBuf::from("/v"));
        let view = Clones::new(view, |name| name.ends_with(b".clone"));
        let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
        let read = Read::new(&view, &mocha, &classes, size);
        for dir in (0..view.len()).filter(|&id| view.node(id).is_dir()) {
            let given = tree_rows_of(&view, dir, size);
            let shown = read.list(dir);
            prop_assert_eq!(
                shown.iter().map(|row| &row.0).collect::<Vec<_>>(),
                given.iter().map(|row| &row.0).collect::<Vec<_>>()
            );
            let listed = read.viewing().children(&read.ctx(), dir);
            prop_assert_eq!(&crate::path::siblings(&view, dir, size), &*listed);
            prop_assert_eq!(
                crate::path::largest_child(&view, dir, size),
                listed.first().copied()
            );
            // Whole percentages of a share `tree` gives to a tenth.
            for (shown, given) in shown.iter().zip(&given) {
                prop_assert!((shown.1 - given.1).abs() <= 0.6, "{:?} {:?}", shown, given);
            }
            let sum: f64 = shown.iter().map(|row| row.1).sum();
            let rounding = 0.5 * f64::from(u32::try_from(shown.len()).unwrap());
            prop_assert!(sum <= 100.0 + rounding, "{:?}", shown);
            for (&id, (_, parent, scan)) in listed.iter().zip(&given) {
                for (label, pct) in [("parent", parent), ("scan", scan)] {
                    let got = read.selected(id, label);
                    prop_assert!((got - pct).abs() < 0.11, "{label} {got} {pct}");
                }
            }
        }
    }
}
