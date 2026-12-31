//! P4-TUI-06: marks and the mark pane, on the canvas's example tree: what
//! `d` keeps, the pane's table beside `clean`'s, what a plan with a refused
//! item says, the freed tiles and the reload; and on a small tree on disk,
//! saved: a mark planned at its own path and never where a folder that
//! has become a link leads, the question asked once, a paste that is not
//! keys. P5-CORE-04: what the pane says of an item that changed since the
//! scan, and the pane measuring beside the viewer, each plan run here when
//! the test says. Nothing here moves a file. The plan made again after
//! `yes` moves what it holds as it lands ([`Pane::land`]), but in these
//! tests that move fails the test instead (`mark::trash`): a test process
//! keeps the caller's own environment, and with it the real Trash. Moves
//! are tested through the binary, in `duscope/tests/pty`, where the test
//! environment keeps the Trash to the test's own.

use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs;
use std::io::{Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crossterm::event::{Event, KeyCode};
use duscope_core::CoreError;
use duscope_core::arena::Arena;
use duscope_core::clean::CleanOutcome;
use duscope_core::envelope::{CleanPlan, ErrorObject, PlanItem};
use duscope_core::index::{Index, IndexWriter, ScanId, ScanMeta, index_path};
use duscope_core::interchange::import::{ImportFormat, import};
use duscope_core::query::{ArenaView, SizeKind, Subtree, TreeView, abs_path};
use duscope_core::rollup::{RollUp, roll_up};
use duscope_core::rules::Classes;
use duscope_testkit::{TestEnv, golden};
use duscope_treemap::cells::Depth;
use duscope_treemap::packs::Pack;
use duscope_treemap::paint::ColorBy;
use ratatui_core::backend::TestBackend;
use ratatui_core::buffer::Buffer;
use ratatui_core::layout::Rect;
use ratatui_core::terminal::Terminal;

use super::{
    Answer, Body, DECLINED, Marks, Pane, PlanJob, Planner, State, Toggled, changed_note, plan_rows,
    unread_note,
};
use crate::cursor::tests::{char, first_frame, key, press};
use crate::panes::Sources;
use crate::panes::tests::{classes, mockup, opts, status};
use crate::widgets::Canvas;
use crate::{App, Effects, Ended, Flow, Input, run_session, snapshot};

fn mockup_view(tree: &(Arena, RollUp)) -> ArenaView<'_> {
    ArenaView::new(&tree.0, &tree.1, PathBuf::from("/Users/alex/Library"))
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

fn id_of(view: &dyn TreeView, path: &str) -> u32 {
    (0..view.len())
        .find(|&id| view.path(id) == path.as_bytes())
        .unwrap_or_else(|| panic!("no {path}"))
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

/// A plan of two items and one that is refused, as `clean_plan` would make
/// it of them; none of the paths has to exist.
fn plan_with_refusal() -> CleanPlan {
    let item =
        |path: &str, kind: &'static str, bytes: u64, reason: Option<&'static str>| PlanItem {
            path: path.to_owned(),
            path_bytes: path.as_bytes().to_vec(),
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            name_raw: None,
            kind,
            allocated_bytes: bytes,
            frees_bytes: Some(bytes),
            frees_kind: Some("exact"),
            nlink: Some(1),
            links_outside_subtree: Some(0),
            regenerable_by: None,
            action: if reason.is_some() { "refused" } else { "trash" },
            reason,
            outcome: None,
            error: None,
            path_raw: None,
        };
    CleanPlan {
        items: vec![
            item(
                "/Users/alex/Library/Caches/Homebrew/downloads",
                "dir",
                3_145_728,
                None,
            ),
            item("/Users/alex/Library/Logs/old.log", "file", 8192, None),
            item(
                "/Users/alex/Library/Containers",
                "symlink",
                1024,
                Some("symlink"),
            ),
        ],
        total_allocated_bytes: 3_153_920,
        total_frees_bytes: 3_153_920,
        method: "trash",
        confirmation_required: true,
    }
}

/// A plan of the same two items, nothing refused.
fn plan() -> CleanPlan {
    let mut plan = plan_with_refusal();
    plan.items.pop();
    plan
}

fn iec(n: u64) -> String {
    duscope_core::query::human_size(n)
}

/// A frame of `body` over a plain 120×40 screen.
fn frame(body: &Body, pack: &Pack, w: u16, h: u16) -> String {
    let mut canvas = Canvas::new(w, h, pack, duscope_treemap::paint::Glyphs::Unicode);
    body.draw(&mut canvas, Rect::new(0, 2, w, h - 3));
    let mut buf = Buffer::empty(Rect::new(0, 0, w, h));
    crate::app::copy(&canvas.cells, Depth::TrueColor, buf.area, &mut buf);
    snapshot(&buf)
}

#[test]
fn p4_tui_06_d_marks_and_unmarks_a_folder_covers_what_is_inside() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let safari = id_of(&view, "Caches/com.apple.Safari");
    let wal = id_of(&view, "Caches/com.apple.Safari/Cache.db-wal");
    let downloads = id_of(&view, "Caches/Homebrew/downloads");
    let mut marks = Marks::default();
    assert_eq!(marks.toggle(&view, 0), Toggled::Root);
    assert!(marks.is_empty());
    assert_eq!(marks.toggle(&view, wal), Toggled::Marked);
    assert_eq!(marks.toggle(&view, wal), Toggled::Unmarked);
    assert!(marks.is_empty());
    // Inside a marked folder an entry is not marked again.
    assert_eq!(marks.toggle(&view, safari), Toggled::Marked);
    assert_eq!(marks.toggle(&view, wal), Toggled::Inside(safari));
    assert_eq!(marks.ids(), [safari]);
    // A folder's mark replaces the marks inside it.
    let mut marks = Marks::default();
    assert_eq!(marks.toggle(&view, wal), Toggled::Marked);
    assert_eq!(marks.toggle(&view, downloads), Toggled::Marked);
    assert_eq!(marks.toggle(&view, safari), Toggled::Marked);
    assert_eq!(marks.ids(), [downloads, safari]);
    let size = SizeKind::Allocated;
    assert_eq!(
        marks.total(&view, size),
        view.node(safari).size(size) + view.node(downloads).size(size)
    );
    assert_eq!(marks.len(), 2);
}

#[test]
fn p4_tui_06_d_shows_on_the_key_line_and_cap_d_without_a_saved_scan_says_so() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let selected = app.selected();
    // `D` with nothing marked says what `d` does; the keys come back.
    assert_eq!(press(&mut app, &mut terminal, &char('D')), Flow::Redraw);
    assert!(text_of(terminal.backend().buffer()).contains("nothing is marked: d marks"));
    assert_eq!(press(&mut app, &mut terminal, &char('x')), Flow::Redraw);
    // The root cannot be marked: `G` ... the cursor starts on a file.
    assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
    let frame = text_of(terminal.backend().buffer());
    assert!(frame.contains("1 marked · "), "{frame}");
    assert!(frame.contains("selected · marked"), "{frame}");
    assert_eq!(app.marked_ids(), [selected]);
    // `d` again unmarks.
    assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
    let frame = text_of(terminal.backend().buffer());
    assert!(!frame.contains(" marked · "), "{frame}");
    assert!(app.marked_ids().is_empty());
    // Marked again, `D` opens the pane; this scan is not saved, and the
    // pane says so and moves nothing.
    assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
    assert_eq!(press(&mut app, &mut terminal, &char('D')), Flow::Redraw);
    assert!(app.pane_open());
    let frame = text_of(terminal.backend().buffer());
    assert!(frame.contains("mark pane · 1 marked"), "{frame}");
    assert!(frame.contains("clean plans from a saved scan"), "{frame}");
    assert!(frame.contains("nothing was moved"), "{frame}");
    assert!(frame.contains("⏎ confirm"), "{frame}");
    // Keys go to the pane: `q` does not quit; `Esc` closes; the mark stays.
    assert_eq!(press(&mut app, &mut terminal, &char('q')), Flow::Wait);
    assert!(app.pane_open());
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Esc)),
        Flow::Redraw
    );
    assert!(!app.pane_open());
    assert_eq!(app.marked_ids(), [selected]);
    // Ctrl-C quits from the pane as from anywhere.
    assert_eq!(press(&mut app, &mut terminal, &char('D')), Flow::Redraw);
    let ctrl_c = crossterm::event::Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Char('c'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    assert_eq!(press(&mut app, &mut terminal, &ctrl_c), Flow::Quit);
}

#[test]
fn p4_tui_06_the_plan_is_printed_as_clean_prints_it() {
    // The grid of `out::table`, by hand: right-aligned columns two apart,
    // the path last and whole, and the line under the table.
    let plan = plan_with_refusal();
    let (rows, line) = plan_rows(&plan, &iec);
    let lines: Vec<String> = rows.iter().map(super::PlanRow::whole).collect();
    assert_eq!(
        lines,
        [
            "          action     size    frees  path",
            "           trash  3.0 MiB  3.0 MiB  /Users/alex/Library/Caches/Homebrew/downloads",
            "           trash  8.0 KiB  8.0 KiB  /Users/alex/Library/Logs/old.log",
            "refused: symlink  1.0 KiB  1.0 KiB  /Users/alex/Library/Containers",
        ]
    );
    assert_eq!(
        line,
        "2 items to move to the Trash: 3.0 MiB on disk, 3.0 MiB freed once the Trash is \
         emptied · 1 refused"
    );
    // The `-` of a frees that is not known, a control character in a path.
    let mut plan = super::tests::plan();
    plan.items[1].frees_bytes = None;
    plan.items[1].path = "/Users/alex/a\nb".to_owned();
    let (rows, _) = plan_rows(&plan, &iec);
    assert!(
        rows[2].whole().ends_with("   -  /Users/alex/a\\x0ab"),
        "{rows:?}"
    );
}

#[test]
fn p4_tui_06_the_pane_asks_for_yes_or_says_why_it_cannot() {
    let (mocha, roles) = (
        Pack::named("mocha").unwrap(),
        Pack::named("mocha").unwrap().roles,
    );
    // A plan that moves: the table, the line, the question.
    let body = Body::planned(&plan(), 2, "ye", &iec, &roles);
    golden(
        "view_mark_pane_mockup_120x40.snap",
        &frame(&body, &mocha, 120, 40),
    );
    let text = frame(&body, &mocha, 120, 40);
    assert!(text.contains("╭─ mark pane · 2 marked "), "{text}");
    assert!(text.contains("2 items to move to the Trash"), "{text}");
    assert!(
        text.contains("Type yes to move them to the Trash: ye▌"),
        "{text}"
    );

    // A refused item: no question, and why nothing moves.
    let body = Body::planned(&plan_with_refusal(), 3, "", &iec, &roles);
    assert_eq!(body.answer, None);
    golden(
        "view_mark_pane_refused_mockup_120x40.snap",
        &frame(&body, &mocha, 120, 40),
    );
    let text = frame(&body, &mocha, 120, 40);
    assert!(text.contains("refused: symlink"), "{text}");
    assert!(
        text.contains("1 of the 3 items cannot be moved to the Trash, so nothing is moved"),
        "{text}"
    );
    assert!(!text.contains("Type yes"), "{text}");

    // Moved, one of them failed: its outcome, the failure and `clean`'s
    // line; no question.
    let mut acted = plan();
    acted.items[0].outcome = Some("trashed");
    acted.items[1].outcome = Some("failed");
    acted.items[1].error = Some(ErrorObject {
        code: "trash_unavailable",
        message: "the volume has no Trash".to_owned(),
        hint: None,
        retryable: false,
        fixable_by: "user",
    });
    let outcome = CleanOutcome {
        trashed_count: 1,
        trashed_bytes: 3_145_728,
        deleted_count: 0,
        freed_bytes: 0,
        failed_count: 1,
    };
    let body = Body::acted(&acted, &outcome, 2, &iec, &roles);
    let text = frame(&body, &mocha, 120, 40);
    assert!(text.contains("trashed"), "{text}");
    assert!(
        text.contains("failed: /Users/alex/Library/Logs/old.log: the volume has no Trash"),
        "{text}"
    );
    assert!(
        text.contains("moved 1 item to the Trash, 3.0 MiB (not yet freed) · 1 not moved"),
        "{text}"
    );

    // No plan: the reason, in the pane.
    let body = Body::unplanned("/gone does not exist", 1, &roles);
    let text = frame(&body, &mocha, 120, 40);
    assert!(text.contains("/gone does not exist"), "{text}");
    assert!(text.contains("nothing was moved"), "{text}");
}

#[test]
fn p4_tui_06_the_pane_cuts_a_long_path_from_the_left_and_counts_what_does_not_fit() {
    let (mocha, roles) = (
        Pack::named("mocha").unwrap(),
        Pack::named("mocha").unwrap().roles,
    );
    let mut plan = plan();
    let mut long = "/Users/alex/".to_owned();
    long.push_str(&"very-long-folder-name/".repeat(4));
    long.push_str("keep-this-end.bin");
    plan.items[0].path = long;
    // More rows than fit at 80×24: a `… n more` row, and the line and
    // the question still shown.
    let filler = plan.items[1].clone();
    for _ in 0..30 {
        plan.items.push(filler.clone());
    }
    let body = Body::planned(&plan, 32, "", &iec, &roles);
    let text = frame(&body, &mocha, 80, 24);
    assert!(text.contains("…"), "{text}");
    assert!(text.contains("keep-this-end.bin"), "{text}");
    let more = text
        .lines()
        .find(|l| l.contains(" more"))
        .unwrap_or_else(|| panic!("{text}"));
    assert!(more.contains("… "), "{text}");
    assert!(text.contains("to move to the Trash"), "{text}");
    assert!(text.contains("Type yes to move them"), "{text}");
    let question_row = text
        .lines()
        .position(|l| l.contains("Type yes"))
        .unwrap_or(99);
    assert!(question_row < 24, "{text}");
}

#[test]
fn p4_tui_06_freed_tiles_and_marks_on_the_map() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let wal = id_of(&view, "Caches/com.apple.Safari/Cache.db-wal");
    let downloads = id_of(&view, "Caches/Homebrew/downloads");
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    app.free(wal);
    app.free(downloads);
    assert_eq!(press(&mut app, &mut terminal, &char('x')), Flow::Wait);
    // The freed entries are drawn with the next frame.
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let buf = terminal.backend().buffer().clone();
    golden("view_freed_mockup_120x40.snap", &snapshot(&buf));
    let text = text_of(&buf);
    assert!(text.contains(" freed "), "{text}");
    // The cursor is drawn over its tile; it starts on the freed file.
    assert!(text.contains("selected · freed"), "{text}");
    // `d` on what has gone says so, and marks nothing.
    assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
    assert!(text_of(terminal.backend().buffer()).contains("in the Trash already"));
    assert!(app.marked_ids().is_empty());

    // Marks outlined on the map.
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    app.jump(downloads);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
    // The cursor drawn off it, so its outline is the mark's.
    app.jump(wal);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let buf = terminal.backend().buffer().clone();
    golden("view_marks_mockup_120x40.snap", &snapshot(&buf));
    let text = text_of(&buf);
    assert!(text.contains("┏ ✕"), "{text}");
    assert!(text.contains(" marked · "), "{text}");
}

#[test]
fn p4_tui_06_the_siblings_and_the_list_show_the_marks() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    press(&mut app, &mut terminal, &char('d'));
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("✕ Cache.d"), "{text}");
    press(&mut app, &mut terminal, &char('2'));
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("✕ Cache.db-wal"), "{text}");
    press(&mut app, &mut terminal, &char('3'));
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("✕ Cache.db-wal"), "{text}");
}

#[test]
fn p4_tui_06_r_asks_the_binary_and_landing_reloads() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    // Without a binary behind it: says so.
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(press(&mut app, &mut terminal, &char('r')), Flow::Redraw);
    assert!(text_of(terminal.backend().buffer()).contains("rescan is not available"));

    let starts = Rc::new(Cell::new(0));
    let counter = Rc::clone(&starts);
    let mut app = viewer(&view, &mocha, &classes);
    app.with_effects(Effects {
        rescan: Some(Box::new(move || {
            counter.set(counter.get() + 1);
            Ok(())
        })),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(press(&mut app, &mut terminal, &char('r')), Flow::Redraw);
    assert_eq!(starts.get(), 1);
    let header: String = text_of(terminal.backend().buffer())
        .lines()
        .next()
        .unwrap()
        .to_owned();
    assert!(header.contains("rescanning…"), "{header}");
    // One at a time.
    assert_eq!(press(&mut app, &mut terminal, &char('r')), Flow::Redraw);
    assert_eq!(starts.get(), 1);
    assert!(text_of(terminal.backend().buffer()).contains("a rescan is running"));

    // The pane waits for it: a move now would be back on the map when
    // the rescan, begun before the move, lands.
    assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
    assert_eq!(press(&mut app, &mut terminal, &char('D')), Flow::Redraw);
    assert!(!app.pane_open());
    assert!(text_of(terminal.backend().buffer()).contains("a rescan is running: D opens"));

    // A landing reloads, through `run_session`'s return.
    assert_eq!(app.input(Input::Landed), Flow::Reload);

    // Waiting for the filter prompt to close.
    let mut app = viewer(&view, &mocha, &classes);
    app.with_effects(Effects {
        rescan: Some(Box::new(|| Ok(()))),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 120, 40);
    press(&mut app, &mut terminal, &char('r'));
    press(&mut app, &mut terminal, &char('/'));
    assert_eq!(app.input(Input::Landed), Flow::Redraw);
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Esc)),
        Flow::Reload
    );

    // A failure says why, and the viewer stays.
    let mut app = viewer(&view, &mocha, &classes);
    assert_eq!(
        app.input(Input::RescanFailed("no such volume".to_owned())),
        Flow::Redraw
    );

    // The loop returns on a landing and on `q`.
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
    let mut script = vec![Input::Landed].into_iter();
    let ended = run_session(&mut terminal, &mut app, || {
        Ok::<_, std::convert::Infallible>(script.next().unwrap())
    })
    .unwrap();
    assert_eq!(ended, Ended::Reload);
}

/// A tree of `kids` under `/r`, read from an ncdu export.
fn tree_of(kids: &str) -> (Arena, RollUp) {
    tree_at("/r", kids)
}

/// A tree of `kids` under `root`, read from an ncdu export.
fn tree_at(root: &str, kids: &str) -> (Arena, RollUp) {
    let json = format!(r#"[1,2,{{"progname":"ncdu"}},[{{"name":"{root}"}}{kids}]]"#);
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

#[test]
fn p4_tui_06_a_reload_keeps_the_view_the_cursor_and_the_marks_by_path() {
    let f = |name: &str, kib: u64| {
        format!(r#"{{"name":"{name}","asize":{0},"dsize":{0}}}"#, kib * 1024)
    };
    let d = |name: &str, kids: String| format!(r#",[{{"name":"{name}"}},{kids}]"#);
    let old = tree_of(&format!(
        "{}{}{}",
        d("keep", format!("{},{}", f("a.bin", 80), f("b.bin", 40))),
        d("gone", f("c.bin", 20)),
        format_args!(",{}", f("f.bin", 10))
    ));
    let new = tree_of(&format!(
        "{}{}",
        d("keep", format!("{},{}", f("b.bin", 40), f("d.bin", 30))),
        format_args!(",{}", f("f.bin", 11))
    ));
    let old_view = ArenaView::new(&old.0, &old.1, PathBuf::from("/r"));
    let new_view = ArenaView::new(&new.0, &new.1, PathBuf::from("/r"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&old_view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    // Zoom into `keep`, put the cursor on `a.bin`, sort, the list view,
    // and two marks: one that will go, one that stays.
    app.jump(id_of(&old_view, "keep"));
    press(&mut app, &mut terminal, &char('z'));
    app.jump(id_of(&old_view, "keep/a.bin"));
    press(&mut app, &mut terminal, &char('s'));
    press(&mut app, &mut terminal, &char('2'));
    let mut marked = Marks::default();
    marked.toggle(&old_view, id_of(&old_view, "gone/c.bin"));
    marked.toggle(&old_view, id_of(&old_view, "f.bin"));
    app.set_marks(marked);
    let carried = app.carry();

    let mut app = viewer(&new_view, &mocha, &classes);
    app.restore(carried);
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(app.tab_label(), "list");
    // The file under the cursor has gone: the cursor is on its folder,
    // still inside the zoom.
    let keep = id_of(&new_view, "keep");
    assert_eq!(app.selected(), keep);
    assert_eq!(app.zoom_root(), keep);
    // The mark on what is gone is gone with it, and the notice counts it;
    // the other is kept.
    assert_eq!(app.marked_ids(), [id_of(&new_view, "f.bin")]);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("rescanned · 1 mark dropped: not in the new scan"),
        "{text}"
    );
    assert!(text.contains("by name"), "{text}");
    // What the reload forgot: the freed tiles (a new App has none) and the
    // answer.
    assert_eq!(press(&mut app, &mut terminal, &char('x')), Flow::Redraw);
}

#[test]
fn p4_tui_06_a_reload_rooted_elsewhere_never_moves_a_mark_onto_another_entry() {
    let f = |name: &str, kib: u64| {
        format!(r#"{{"name":"{name}","asize":{0},"dsize":{0}}}"#, kib * 1024)
    };
    let d = |name: &str, kids: String| format!(r#",[{{"name":"{name}"}},{kids}]"#);
    // The viewer on `/r/proj`, a folder of the saved scan of `/r`, with
    // `build` marked: `/r/proj/build`.
    let old = tree_at(
        "/r/proj",
        &format!(
            "{}{}",
            d("build", f("x.bin", 80)),
            format_args!(",{}", f("main.rs", 4))
        ),
    );
    let old_view = ArenaView::new(&old.0, &old.1, PathBuf::from("/r/proj"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&old_view, &mocha, &classes);
    let mut marked = Marks::default();
    marked.toggle(&old_view, id_of(&old_view, "build"));
    app.set_marks(marked);
    let carried = app.carry();

    // `proj` has gone, and the rescan's viewer falls back to the scan's
    // root, `/r`, which has a `build` of its own: `/r/build` is another
    // folder, and the mark does not land on it.
    let new = tree_at(
        "/r",
        &format!(
            "{}{}",
            d("build", f("y.bin", 90)),
            format_args!(",{}", f("other.bin", 10))
        ),
    );
    let new_view = ArenaView::new(&new.0, &new.1, PathBuf::from("/r"));
    let mut app = viewer(&new_view, &mocha, &classes);
    app.restore(carried);
    assert!(app.marked_ids().is_empty(), "{:?}", app.marked_ids());
    let terminal = first_frame(&app, 120, 40);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("rescanned · 1 mark dropped: not in the new scan"),
        "{text}"
    );

    // Where the new scan still holds `/r/proj/build`, under a root above
    // the old one, the mark lands on it: the same path, not the same
    // relative one.
    let mut app = viewer(&old_view, &mocha, &classes);
    let mut marked = Marks::default();
    marked.toggle(&old_view, id_of(&old_view, "build"));
    app.set_marks(marked);
    let carried = app.carry();
    let kept = tree_at(
        "/r",
        &format!(
            "{}{}",
            d("build", f("y.bin", 90)),
            d(
                "proj",
                format!("[{{\"name\":\"build\"}},{}]", f("x.bin", 80))
            )
        ),
    );
    let kept_view = ArenaView::new(&kept.0, &kept.1, PathBuf::from("/r"));
    let mut app = viewer(&kept_view, &mocha, &classes);
    app.restore(carried);
    assert_eq!(app.marked_ids(), [id_of(&kept_view, "proj/build")]);
    let terminal = first_frame(&app, 120, 40);
    let text = text_of(terminal.backend().buffer());
    assert!(!text.contains("dropped"), "{text}");
}

/// A tree on disk in `env`'s scratch directory (`big.bin`, `dir/b.bin`,
/// `small.bin`), and its saved scan, read from an ncdu export of the same
/// names and sizes: what `clean_plan` reads as a scan of the tree.
fn on_disk(env: &TestEnv) -> (PathBuf, Index) {
    let root = fs::canonicalize(env.tmp_dir()).unwrap().join("tree");
    fs::create_dir_all(root.join("dir")).unwrap();
    fs::write(root.join("big.bin"), vec![1u8; 64 * 1024]).unwrap();
    fs::write(root.join("dir/b.bin"), vec![2u8; 16 * 1024]).unwrap();
    fs::write(root.join("small.bin"), vec![3u8; 4 * 1024]).unwrap();
    let file =
        |name: &str, bytes: u64| format!(r#"{{"name":"{name}","asize":{bytes},"dsize":{bytes}}}"#);
    let kids = format!(
        ",{},[{{\"name\":\"dir\"}},{}],{}",
        file("big.bin", 64 * 1024),
        file("b.bin", 16 * 1024),
        file("small.bin", 4 * 1024)
    );
    let root_text = root.to_str().unwrap();
    let tree = tree_at(root_text, &kids);
    let meta = ScanMeta {
        scan_id: ScanId::new(root_text.as_bytes(), 1, [0; 8]),
        root: root_text.as_bytes().to_vec(),
        root_as_given: root_text.as_bytes().to_vec(),
        started_at: 1,
        finished_at: 2,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 1,
        size_kind: "allocated",
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: 0,
        vanished_count: 0,
        excluded_count: 0,
        clones_unavailable: true,
        incremental: false,
        parent_scan_id: None,
        source: "scan".to_owned(),
        tool_version: "0.0.0".to_owned(),
    };
    let dir = env.tmp_dir().join("index");
    fs::create_dir_all(&dir).unwrap();
    IndexWriter::write(&tree.0, &tree.1, &meta, &dir).unwrap();
    let index = Index::open(&index_path(&dir, &meta.scan_id)).unwrap();
    (root, index)
}

/// What `D` asked for, kept for the test to run when it likes, as the
/// binary's thread would.
type Jobs = Rc<RefCell<Vec<PlanJob>>>;

/// Gives `app` a planner that keeps each job in the [`Jobs`] returned.
fn planning(app: &mut App<'_>) -> Jobs {
    let jobs: Jobs = Rc::default();
    let kept = Rc::clone(&jobs);
    app.with_effects(Effects {
        plan: Some(Box::new(move |job| {
            kept.borrow_mut().push(job);
            Ok(())
        })),
        ..Effects::default()
    });
    jobs
}

fn no_env(_: &str) -> Option<OsString> {
    None
}

/// Makes the plan `app` waits for and hands it over, as the binary does.
fn land(app: &mut App<'_>, terminal: &mut Terminal<TestBackend>, jobs: &Jobs) {
    let job = jobs.borrow_mut().remove(0);
    assert_eq!(app.input(Input::Planned(job.run(&no_env))), Flow::Redraw);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
}

/// The pane of `marks` with its plan made and landed.
fn planned_pane(marks: &Marks, index: &Index) -> Pane {
    let jobs: Jobs = Rc::default();
    let kept = Rc::clone(&jobs);
    let mut start: Planner<'_> = Box::new(move |job| {
        kept.borrow_mut().push(job);
        Ok(())
    });
    let mut pane = Pane::open(marks, index, &Sources::of(index), 1, Some(&mut start));
    let job = jobs.borrow_mut().remove(0);
    assert!(pane.land(job.run(&no_env)));
    pane
}

/// The plan of the pane `pane`, which must have one.
fn planned(pane: &Pane) -> &CleanPlan {
    match &pane.state {
        State::Planned(plan) => &plan.plan,
        other => panic!("no plan: {other:?}"),
    }
}

#[test]
fn p4_tui_06_a_mark_is_planned_at_its_own_path() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let mut marks = Marks::default();
    marks.toggle(&index, id_of(&index, "dir/b.bin"));
    // As scanned: the path the scan holds, to be moved.
    let pane = planned_pane(&marks, &index);
    let item = &planned(&pane).items[0];
    assert_eq!((item.action, item.reason), ("trash", None));
    assert_eq!(item.path, root.join("dir/b.bin").to_string_lossy());
    assert!(pane.asks());

    // `dir` replaced since the scan by a link to a folder outside the
    // scan's root: the mark is not planned where the link leads, which is
    // where `clean` of the path would plan it (and refuse it,
    // `outside_root`); the plan fails, and the pane asks nothing.
    let outside = fs::canonicalize(env.tmp_dir()).unwrap().join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("b.bin"), vec![9u8; 1024]).unwrap();
    fs::rename(root.join("dir"), root.join("dir.old")).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("dir")).unwrap();
    let pane = planned_pane(&marks, &index);
    let State::Unplanned(why) = &pane.state else {
        panic!("a plan of what the mark's path leads to: {:?}", pane.state);
    };
    assert!(
        why.ends_with(&format!(" leads to {}", outside.display())),
        "{why}"
    );
    assert!(!pane.asks());
    assert!(outside.join("b.bin").exists());
}

#[test]
fn p4_tui_06_a_mark_whose_folder_leads_elsewhere_plans_nothing() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let mut marks = Marks::default();
    marks.toggle(&index, id_of(&index, "dir/b.bin"));
    // `dir` replaced since the scan by a link to `other`, a folder inside
    // the scan's root that holds a `b.bin` of its own: the mark's path now
    // leads to that other entry, which the plan must never offer.
    let other = root.join("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("b.bin"), vec![9u8; 1024]).unwrap();
    fs::rename(root.join("dir"), root.join("dir.old")).unwrap();
    std::os::unix::fs::symlink(&other, root.join("dir")).unwrap();
    let mut pane = planned_pane(&marks, &index);
    let State::Unplanned(why) = &pane.state else {
        panic!("a plan of what the mark's path leads to: {:?}", pane.state);
    };
    assert_eq!(
        why,
        &format!(
            "the folder of a mark leads elsewhere now: {} leads to {}",
            root.join("dir").display(),
            other.display()
        )
    );
    // No question, so no `yes` reaches `clean_execute`.
    assert!(!pane.asks());
    assert!("yes".chars().all(|c| !pane.typed(c)));
    assert_eq!(pane.answer(&iec), Answer::Unasked);
    let mocha = Pack::named("mocha").unwrap();
    let mut canvas = Canvas::new(120, 40, &mocha, duscope_treemap::paint::Glyphs::Unicode);
    pane.draw(&mut canvas, Rect::new(0, 2, 120, 37), &iec);
    let mut buf = Buffer::empty(Rect::new(0, 0, 120, 40));
    crate::app::copy(&canvas.cells, Depth::TrueColor, buf.area, &mut buf);
    let text = snapshot(&buf);
    assert!(
        text.contains("the folder of a mark leads elsewhere now: "),
        "{text}"
    );
    assert!(text.contains("nothing was moved"), "{text}");
    assert!(!text.contains("Type yes"), "{text}");
    assert!(other.join("b.bin").exists());
    assert!(root.join("dir.old/b.bin").exists());
}

#[test]
fn p4_tui_06_a_wrong_answer_closes_the_pane_and_a_paste_is_not_keys() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = App::new(
        &index,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let jobs = planning(&mut app);
    let mut terminal = first_frame(&app, 120, 40);
    // A paste of the keys that would mark, open the pane and answer it is
    // not those keys.
    let paste = |text: &str| Event::Paste(text.to_owned());
    assert_eq!(
        press(&mut app, &mut terminal, &paste("dDyes\r")),
        Flow::Wait
    );
    assert!(app.marked_ids().is_empty());
    assert!(!app.pane_open());

    let big = id_of(&index, "big.bin");
    app.jump(big);
    press(&mut app, &mut terminal, &char('d'));
    press(&mut app, &mut terminal, &char('D'));
    assert!(app.pane_open());
    land(&mut app, &mut terminal, &jobs);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("Type yes to move them to the Trash: ▌"),
        "{text}"
    );
    // In the pane a paste holding `yes` is not typed either.
    assert_eq!(press(&mut app, &mut terminal, &paste("yes\r")), Flow::Wait);
    assert_eq!(press(&mut app, &mut terminal, &char('n')), Flow::Redraw);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("Type yes to move them to the Trash: n▌"),
        "{text}"
    );
    // A wrong answer closes the pane, moving nothing: the question is asked
    // once, as `clean` asks it. The mark stays.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    assert!(!app.pane_open());
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains(DECLINED), "{text}");
    assert_eq!(app.marked_ids(), [big]);
    assert!(root.join("big.bin").exists());
    // `D` asks again, from the start; so does an empty answer close it.
    press(&mut app, &mut terminal, &char('D'));
    assert!(app.pane_open());
    land(&mut app, &mut terminal, &jobs);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("Type yes to move them to the Trash: ▌"),
        "{text}"
    );
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    assert!(!app.pane_open());
    assert!(root.join("big.bin").exists());
}

#[test]
fn p4_tui_06_a_paste_is_text_in_the_filter_prompt_and_never_applies_it() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let paste = |text: &str| Event::Paste(text.to_owned());
    // Outside the prompt a paste does nothing.
    assert_eq!(press(&mut app, &mut terminal, &paste("/*.db")), Flow::Wait);
    assert_eq!(app.filter, None);
    // In it, the text up to the first line break, without control
    // characters; the line break does not apply the filter.
    press(&mut app, &mut terminal, &char('/'));
    assert_eq!(
        press(&mut app, &mut terminal, &paste("*.d\u{1b}b\nd")),
        Flow::Redraw
    );
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains(">  *.db▌"), "{text}");
    assert_eq!(app.filter, None);
    // A paste of nothing it keeps changes nothing.
    assert_eq!(press(&mut app, &mut terminal, &paste("\n*")), Flow::Wait);
    // `⏎`, typed, applies it.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    assert_eq!(app.filter.as_deref(), Some("*.db"));
}

#[test]
fn p4_tui_06_d_refuses_a_folder_that_holds_what_was_moved() {
    let tree = mockup();
    let view = mockup_view(&tree);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let caches = id_of(&view, "Caches");
    let safari = id_of(&view, "Caches/com.apple.Safari");
    let wal = id_of(&view, "Caches/com.apple.Safari/Cache.db-wal");
    let downloads = id_of(&view, "Caches/Homebrew/downloads");
    // The file moved to the Trash, as the pane's `yes` records it.
    app.free(wal);
    // Its folder, and the one above that, still count its bytes in the
    // saved scan: `d` refuses them and says why, so nothing is counted
    // twice.
    for folder in [safari, caches] {
        app.jump(folder);
        assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
        assert!(app.marked_ids().is_empty());
        let text = text_of(terminal.backend().buffer());
        assert!(
            text.contains("this holds what was moved to the Trash: r rescans it first"),
            "{text}"
        );
    }
    // The file itself is in the Trash already.
    app.jump(wal);
    press(&mut app, &mut terminal, &char('d'));
    assert!(app.marked_ids().is_empty());
    assert!(text_of(terminal.backend().buffer()).contains("this is in the Trash already"));
    // A folder that holds nothing moved is marked, and the marked total is
    // its own bytes.
    app.jump(downloads);
    press(&mut app, &mut terminal, &char('d'));
    assert_eq!(app.marked_ids(), [downloads]);
}

#[test]
fn p5_core_04_the_pane_says_an_item_changed_since_the_scan() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    // The saved scan here is read from an ncdu export, which records no
    // times: the file differs from its row, so the plan measures it from
    // the tree, as `clean` does, and the pane says so under its line.
    let mut marks = Marks::default();
    marks.toggle(&index, id_of(&index, "big.bin"));
    let pane = planned_pane(&marks, &index);
    let State::Planned(plan) = &pane.state else {
        panic!("no plan: {:?}", pane.state);
    };
    assert_eq!(plan.changed_count(), 1);
    let item = &plan.plan.items[0];
    let meta = fs::metadata(root.join("big.bin")).unwrap();
    assert_eq!(
        item.allocated_bytes,
        std::os::unix::fs::MetadataExt::blocks(&meta) * 512
    );
    assert_eq!(item.frees_kind, Some("upper_bound"));
    assert!(pane.asks());
    let mocha = Pack::named("mocha").unwrap();
    let mut canvas = Canvas::new(120, 40, &mocha, duscope_treemap::paint::Glyphs::Unicode);
    pane.draw(&mut canvas, Rect::new(0, 2, 120, 37), &iec);
    let mut buf = Buffer::empty(Rect::new(0, 0, 120, 40));
    crate::app::copy(&canvas.cells, Depth::TrueColor, buf.area, &mut buf);
    let text = snapshot(&buf);
    let note = "1 item changed since the saved scan, so the plan measured it from the tree";
    assert!(text.contains(note), "{text}");
    assert!(text.contains("Type yes"), "{text}");
    // As `clean` words its warning, and nothing when nothing changed.
    assert_eq!(changed_note(1).as_deref(), Some(note));
    assert_eq!(
        changed_note(2).as_deref(),
        Some("2 items changed since the saved scan, so the plan measured them from the tree")
    );
    assert_eq!(changed_note(0), None);
}

/// A viewer of a saved scan on disk, `big.bin` marked, whose plans wait for
/// the test.
fn marked<'a>(
    index: &'a Index,
    mocha: &'a Pack,
    classes: &'a Classes,
) -> (App<'a>, Jobs, Terminal<TestBackend>) {
    let mut app = App::new(
        index,
        opts(mocha, classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let jobs = planning(&mut app);
    let mut terminal = first_frame(&app, 120, 40);
    app.jump(id_of(index, "big.bin"));
    press(&mut app, &mut terminal, &char('d'));
    (app, jobs, terminal)
}

#[test]
fn p5_core_04_the_pane_measures_beside_the_viewer_and_esc_gives_it_up() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mut app, jobs, mut terminal) = marked(&index, &mocha, &classes);
    // `D` answers at once: the plan is asked for, not made.
    assert_eq!(press(&mut app, &mut terminal, &char('D')), Flow::Redraw);
    assert!(app.pane_open());
    assert_eq!(jobs.borrow().len(), 1);
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("mark pane · 1 marked"), "{text}");
    assert!(text.contains("measuring 1 item on the disk…"), "{text}");
    assert!(text.contains("Esc gives up"), "{text}");
    assert!(!text.contains("Type yes"), "{text}");
    // The viewer goes on: a resize redraws. Nothing typed counts, before
    // there is a plan to answer, and `⏎` acts on nothing.
    let resize = Event::Resize(100, 30);
    assert_eq!(press(&mut app, &mut terminal, &resize), Flow::Redraw);
    for c in ['y', 'e', 's'] {
        assert_eq!(press(&mut app, &mut terminal, &char(c)), Flow::Wait);
    }
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    assert!(app.pane_open());
    assert!(root.join("big.bin").exists());
    // `Esc` gives it up, and its plan stops.
    assert!(!jobs.borrow()[0].stopped());
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Esc)),
        Flow::Redraw
    );
    assert!(!app.pane_open());
    assert!(jobs.borrow()[0].stopped());
    // What it answers, once it has stopped, is nobody's.
    let job = jobs.borrow_mut().remove(0);
    assert_eq!(app.input(Input::Planned(job.run(&no_env))), Flow::Wait);
    assert!(!app.pane_open());
    assert_eq!(app.marked_ids(), [id_of(&index, "big.bin")]);
}

#[test]
fn p5_core_04_ctrl_c_quits_while_the_pane_measures_and_stops_the_plan() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mut app, jobs, mut terminal) = marked(&index, &mocha, &classes);
    press(&mut app, &mut terminal, &char('D'));
    let ctrl_c = Event::Key(crossterm::event::KeyEvent::new(
        KeyCode::Char('c'),
        crossterm::event::KeyModifiers::CONTROL,
    ));
    assert_eq!(press(&mut app, &mut terminal, &ctrl_c), Flow::Quit);
    assert!(!jobs.borrow()[0].stopped());
    drop(app);
    assert!(jobs.borrow()[0].stopped());
}

#[test]
fn p5_core_04_a_plan_given_up_on_cannot_stand_for_marks_made_since() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mut app, jobs, mut terminal) = marked(&index, &mocha, &classes);
    // A plan of big.bin, finished the moment before the pane is left: the
    // worst a late answer can be.
    press(&mut app, &mut terminal, &char('D'));
    let job = jobs.borrow_mut().remove(0);
    let late = job.run(&no_env);
    press(&mut app, &mut terminal, &key(KeyCode::Esc));
    // The marks change: small.bin instead of big.bin.
    let (big, small) = (id_of(&index, "big.bin"), id_of(&index, "small.bin"));
    press(&mut app, &mut terminal, &char('d'));
    assert!(app.marked_ids().is_empty());
    app.jump(small);
    press(&mut app, &mut terminal, &char('d'));
    assert_eq!(app.marked_ids(), [small]);
    assert_ne!(big, small);
    // The new pane measures; the old plan is not its plan.
    press(&mut app, &mut terminal, &char('D'));
    assert_eq!(app.input(Input::Planned(late)), Flow::Wait);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("measuring 1 item"), "{text}");
    assert!(!text.contains("Type yes"), "{text}");
    assert!(!text.contains("big.bin"), "{text}");
    // Nothing typed moves anything until the plan it answers is shown.
    for c in ['y', 'e', 's'] {
        press(&mut app, &mut terminal, &char(c));
    }
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    assert!(app.pane_open());
    assert!(root.join("big.bin").exists() && root.join("small.bin").exists());
    // Its own plan shows the mark it was asked about, and asks.
    land(&mut app, &mut terminal, &jobs);
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("small.bin"), "{text}");
    assert!(
        text.contains("Type yes to move them to the Trash: ▌"),
        "{text}"
    );
}

#[test]
fn p5_core_04_a_plan_given_up_before_a_reload_is_not_the_reloaded_panes() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mut app, jobs, mut terminal) = marked(&index, &mocha, &classes);
    // `D`, then `Esc`: the plan is given up on, and answers later, on the
    // channel the terminal session keeps across a reload.
    press(&mut app, &mut terminal, &char('D'));
    press(&mut app, &mut terminal, &key(KeyCode::Esc));
    let old = jobs.borrow_mut().remove(0);
    // `r`'s scan lands: the reloaded viewer keeps the mark, and its `D`
    // asks again.
    let carried = app.carry();
    drop(app);
    let mut app = App::new(
        &index,
        opts(&mocha, &classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    );
    let new_jobs = planning(&mut app);
    app.restore(carried);
    let mut terminal = first_frame(&app, 120, 40);
    assert_eq!(app.marked_ids(), [id_of(&index, "big.bin")]);
    press(&mut app, &mut terminal, &char('D'));
    assert_eq!(new_jobs.borrow().len(), 1);
    // The old answer is not the new pane's: it goes on measuring.
    assert_eq!(app.input(Input::Planned(old.run(&no_env))), Flow::Wait);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("measuring 1 item"), "{text}");
    assert!(!text.contains("Type yes"), "{text}");
    // Its own plan lands.
    land(&mut app, &mut terminal, &new_jobs);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("Type yes to move them to the Trash: ▌"),
        "{text}"
    );
}

#[test]
fn p5_core_04_a_plan_that_cannot_start_or_read_its_scan_says_why() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let mut marks = Marks::default();
    marks.toggle(&index, id_of(&index, "big.bin"));
    // The thread could not start.
    let mut start: Planner<'_> = Box::new(|_| Err("out of threads".to_owned()));
    let pane = Pane::open(&marks, &index, &Sources::of(&index), 1, Some(&mut start));
    assert!(matches!(&pane.state, State::Unplanned(why) if why.contains("out of threads")));
    assert!(!pane.asks());
    // No planner behind this viewer.
    let pane = Pane::open(&marks, &index, &Sources::of(&index), 2, None);
    assert!(matches!(&pane.state, State::Unplanned(_)));
    // The saved scan has gone by the time the plan runs.
    let jobs: Jobs = Rc::default();
    let kept = Rc::clone(&jobs);
    let mut start: Planner<'_> = Box::new(move |job| {
        kept.borrow_mut().push(job);
        Ok(())
    });
    let mut pane = Pane::open(&marks, &index, &Sources::of(&index), 3, Some(&mut start));
    fs::remove_file(index.file()).unwrap();
    let job = jobs.borrow_mut().remove(0);
    assert!(pane.land(job.run(&no_env)));
    assert!(
        matches!(&pane.state, State::Unplanned(_)),
        "{:?}",
        pane.state
    );
    assert!(!pane.asks());
}

#[test]
fn p5_core_04_the_pane_says_what_it_could_not_read() {
    assert_eq!(unread_note(0), None);
    assert_eq!(
        unread_note(1).as_deref(),
        Some("1 item could not be read whole, so what it frees is not known")
    );
    assert_eq!(
        unread_note(2).as_deref(),
        Some("2 items could not be read whole, so what they free is not known")
    );
}

// P5-SEC-20: after a failed read of the saved scan the viewer reads, every
// entry reads as empty, so the path of any id is the view's root. `d`, `D`,
// `y` and `o` refuse then, and say why; a mark keeps the path it was made
// with, and a reload carries that path.

/// Makes a read of the saved scan `index` fail, as a damaged page does when
/// a pane reads it: an id past its last entry. From then on every entry of
/// it reads as empty, and a path built from its rows is its view's root.
fn fail_a_read(index: &Index) {
    let _ = index.node(index.len());
    assert!(index.failed());
}

/// What the viewer says of the failed read of `index`.
fn unreadable(index: &Index) -> String {
    format!("cannot read the saved scan: {}", index.failure().unwrap())
}

/// A viewer of `view` with no home and no status.
fn viewer_of<'a>(view: &'a dyn TreeView, pack: &'a Pack, classes: &'a Classes) -> App<'a> {
    App::new(
        view,
        opts(pack, classes, ColorBy::Type),
        Depth::TrueColor,
        None,
        String::new(),
        None,
    )
}

/// The paths of the plans `jobs` holds, for a message.
fn job_paths(jobs: &Jobs) -> Vec<String> {
    jobs.borrow()
        .iter()
        .flat_map(|job| job.paths.iter())
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect()
}

#[test]
fn p5_sec_20_cap_d_plans_nothing_after_a_failed_read_and_says_why() {
    let env = TestEnv::new();
    let (root, first) = on_disk(&env);
    let second = Index::open(first.file()).unwrap();
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    // The viewer rooted at `dir`, below the scan's root, as `view dir` over
    // the saved scan of the tree is, where `clean`'s refusal of the scan's
    // root does not apply; and the viewer at the scan's root.
    let below = Subtree::new(&first, id_of(&first, "dir"));
    let views: [(&dyn TreeView, &Index, &str); 2] =
        [(&below, &first, "b.bin"), (&second, &second, "dir/b.bin")];
    for (view, index, marked) in views {
        let mut app = viewer_of(view, &mocha, &classes);
        let jobs = planning(&mut app);
        let mut terminal = first_frame(&app, 120, 40);
        let id = id_of(view, marked);
        app.jump(id);
        press(&mut app, &mut terminal, &char('d'));
        assert_eq!(app.marked_ids(), [id]);
        fail_a_read(index);
        // What the failed read leaves: the mark's id names the view's root.
        assert_eq!(
            abs_path(view, id),
            view.root_path().as_os_str().as_bytes(),
            "{}",
            root.display()
        );
        // `D` opens the pane, which plans nothing, asks nothing and says
        // why: the read's own error.
        assert_eq!(press(&mut app, &mut terminal, &char('D')), Flow::Redraw);
        assert!(app.pane_open());
        assert!(
            jobs.borrow().is_empty(),
            "a plan was asked of {:?}",
            job_paths(&jobs)
        );
        let text = text_of(terminal.backend().buffer());
        assert!(text.contains(&unreadable(index)), "{text}");
        assert!(text.contains("nothing was moved"), "{text}");
        assert!(!text.contains("Type yes"), "{text}");
        assert!(!text.contains("measuring"), "{text}");
        assert!(!text.contains("refused"), "{text}");
        // Typed and answered, nothing reaches a move.
        for c in "yes".chars() {
            assert_eq!(press(&mut app, &mut terminal, &char(c)), Flow::Wait);
        }
        press(&mut app, &mut terminal, &key(KeyCode::Enter));
        assert!(jobs.borrow().is_empty());
        assert_eq!(app.session().moved_count, 0);
    }
    assert!(root.join("dir/b.bin").exists());
}

#[test]
fn p5_sec_20_d_marks_nothing_after_a_failed_read_and_unmarks_as_before() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    let mut terminal = first_frame(&app, 200, 40);
    let big = id_of(&index, "big.bin");
    let small = id_of(&index, "small.bin");
    app.jump(big);
    press(&mut app, &mut terminal, &char('d'));
    assert_eq!(app.marked_ids(), [big]);
    app.jump(small);
    fail_a_read(&index);
    // A mark made now would hold the path of the view's root: `d` marks
    // nothing and says why.
    assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
    assert_eq!(app.marked_ids(), [big]);
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains(&unreadable(&index)), "{text}");
    // Taking a mark off reads nothing, and still works; marking it again
    // does not.
    let other_env = TestEnv::new();
    let (_other_root, other) = on_disk(&other_env);
    let b = id_of(&other, "dir/b.bin");
    let mut marks = Marks::default();
    assert_eq!(marks.toggle(&other, b), Toggled::Marked);
    fail_a_read(&other);
    assert_eq!(marks.toggle(&other, b), Toggled::Unmarked);
    assert!(marks.is_empty());
    assert_ne!(marks.toggle(&other, b), Toggled::Marked);
    assert!(marks.is_empty());
}

#[test]
fn p5_sec_20_a_mark_keeps_the_path_it_was_made_with() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let b = id_of(&index, "dir/b.bin");
    let mut marks = Marks::default();
    marks.toggle(&index, b);
    // A view that reads another path for the mark's id when `D` is
    // pressed than when `d` was: the plan is of the path the mark was made
    // with, never one built again from rows read since.
    let file =
        |name: &str, bytes: u64| format!(r#"{{"name":"{name}","asize":{bytes},"dsize":{bytes}}}"#);
    let kids = format!(
        ",{},[{{\"name\":\"elsewhere\"}},{}],{}",
        file("big.bin", 64 * 1024),
        file("c.bin", 16 * 1024),
        file("small.bin", 4 * 1024)
    );
    let other = tree_at(root.to_str().unwrap(), &kids);
    let other_view = ArenaView::new(&other.0, &other.1, root.clone());
    assert_eq!(other_view.path(b), b"elsewhere/c.bin");
    let jobs: Jobs = Rc::default();
    let kept = Rc::clone(&jobs);
    let mut start: Planner<'_> = Box::new(move |job| {
        kept.borrow_mut().push(job);
        Ok(())
    });
    let mut pane = Pane::open(
        &marks,
        &other_view,
        &Sources::of(&index),
        1,
        Some(&mut start),
    );
    let marked = root.join("dir/b.bin");
    assert_eq!(job_paths(&jobs), [marked.to_string_lossy()]);
    let job = jobs.borrow_mut().remove(0);
    assert!(pane.land(job.run(&no_env)));
    assert_eq!(planned(&pane).items[0].path, marked.to_string_lossy());
}

#[test]
fn p5_sec_20_a_reload_after_a_failed_read_keeps_each_mark_at_its_path() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    let mut terminal = first_frame(&app, 120, 40);
    let b = id_of(&index, "dir/b.bin");
    app.jump(b);
    press(&mut app, &mut terminal, &char('d'));
    fail_a_read(&index);
    let carried = app.carry();
    // The new scan, read through a connection that met no failed read: the
    // mark lands on the entry at the path it was made with, neither dropped
    // nor moved onto the root.
    let fresh = Index::open(index.file()).unwrap();
    let mut app = viewer_of(&fresh, &mocha, &classes);
    app.restore(carried);
    assert_eq!(app.marked_ids(), [id_of(&fresh, "dir/b.bin")]);
    let terminal = first_frame(&app, 120, 40);
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("rescanned"), "{text}");
    assert!(!text.contains("dropped"), "{text}");
}

#[test]
fn p5_sec_20_y_and_o_refuse_after_a_failed_read() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let below = Subtree::new(&index, id_of(&index, "dir"));
    let mut app = viewer_of(&below, &mocha, &classes);
    let written: Rc<RefCell<Vec<Vec<u8>>>> = Rc::default();
    let opened: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
    let (w, o) = (Rc::clone(&written), Rc::clone(&opened));
    app.with_effects(Effects {
        write: Box::new(move |bytes| {
            w.borrow_mut().push(bytes.to_vec());
            Ok(())
        }),
        open: Box::new(move |path| {
            o.borrow_mut().push(path.to_owned());
            Ok(())
        }),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 200, 40);
    app.jump(id_of(&below, "b.bin"));
    // Before the failed read: the path of the selection.
    press(&mut app, &mut terminal, &char('y'));
    press(&mut app, &mut terminal, &char('o'));
    let b = root.join("dir/b.bin");
    assert_eq!(opened.borrow().as_slice(), std::slice::from_ref(&b));
    assert_eq!(written.borrow().len(), 1);
    fail_a_read(&index);
    // After it, the selection's path would be `dir`, the view's root:
    // neither key copies or shows it, and each says why.
    for c in ['y', 'o'] {
        assert_eq!(press(&mut app, &mut terminal, &char(c)), Flow::Redraw);
        let text = text_of(terminal.backend().buffer());
        assert!(text.contains(&unreadable(&index)), "{c}: {text}");
        assert!(!text.contains("copied "), "{c}: {text}");
        press(&mut app, &mut terminal, &char('x'));
    }
    assert_eq!(written.borrow().len(), 1, "{:?}", written.borrow());
    assert_eq!(opened.borrow().as_slice(), [b], "{:?}", opened.borrow());
}

/// The last row of `terminal`'s frame: the key line.
fn key_line(terminal: &Terminal<TestBackend>) -> String {
    let text = text_of(terminal.backend().buffer());
    text.lines().last().unwrap_or_default().to_owned()
}

#[test]
fn p5_sec_20_the_key_line_names_a_failed_read_from_then_on() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let packs: Vec<Pack> = ["mocha", "dracula"]
        .iter()
        .map(|n| Pack::named(n).unwrap())
        .collect();
    let mut app = viewer_of(&index, &mocha, &classes);
    app.with_packs(&packs);
    let mut terminal = first_frame(&app, 200, 40);
    app.jump(id_of(&index, "big.bin"));
    press(&mut app, &mut terminal, &char('d'));
    assert!(key_line(&terminal).contains("1 marked"));
    press(&mut app, &mut terminal, &char('p'));
    assert!(key_line(&terminal).contains("theme: dracula"));
    press(&mut app, &mut terminal, &char('j'));
    // A read fails, here before a frame a resize draws: from that frame on,
    // the key line says it, before any key that would act on a path, in
    // place of the marks' count, beside the filter's prompt and under the
    // mark pane. Only the word a key leaves until the next key comes before
    // it, on the frames that key draws
    // (`p5_sec_20_the_key_just_pressed_keeps_its_notice_after_a_failed_read`).
    fail_a_read(&index);
    press(&mut app, &mut terminal, &Event::Resize(200, 40));
    let named = unreadable(&index);
    assert!(key_line(&terminal).contains(&named));
    for c in ['j', '3', '1'] {
        press(&mut app, &mut terminal, &char(c));
        let line = key_line(&terminal);
        assert!(line.contains(&named), "{c}: {line}");
        assert!(!line.contains("1 marked"), "{c}: {line}");
    }
    press(&mut app, &mut terminal, &char('/'));
    assert!(key_line(&terminal).contains(&named));
    press(&mut app, &mut terminal, &key(KeyCode::Esc));
    press(&mut app, &mut terminal, &char('D'));
    assert!(app.pane_open());
    let line = key_line(&terminal);
    assert!(line.contains(&named) && line.contains("confirm"), "{line}");
}

#[test]
fn p5_sec_20_i_claims_nothing_exact_for_an_entry_it_could_not_read() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    let mut terminal = first_frame(&app, 200, 40);
    let entries = [id_of(&index, "big.bin"), id_of(&index, "small.bin")];
    app.jump(entries[0]);
    // Read before the failure, `i` says how exact the freeable figure is.
    press(&mut app, &mut terminal, &char('i'));
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("· exact"), "{text}");
    press(&mut app, &mut terminal, &key(KeyCode::Esc));
    fail_a_read(&index);
    // After it, of an entry first read now (where 0 B read as exact) and
    // of the one read before, `i` gives no figure of `explain` and says why.
    for id in [entries[1], entries[0]] {
        app.jump(id);
        press(&mut app, &mut terminal, &char('i'));
        assert!(app.facts_open());
        let text = text_of(terminal.backend().buffer());
        assert!(text.contains("freeable"), "{id}: {text}");
        assert!(!text.contains("exact"), "{id}: {text}");
        assert!(text.contains(&unreadable(&index)), "{id}: {text}");
        press(&mut app, &mut terminal, &key(KeyCode::Esc));
    }
}

#[test]
fn p5_sec_20_a_scan_in_memory_acts_on_no_path_once_its_saved_copy_fails() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    // The scan a viewer ran, held in memory, and the copy it saved, which
    // `i` and `D` read.
    let file =
        |name: &str, bytes: u64| format!(r#"{{"name":"{name}","asize":{bytes},"dsize":{bytes}}}"#);
    let kids = format!(
        ",{},[{{\"name\":\"dir\"}},{}],{}",
        file("big.bin", 64 * 1024),
        file("b.bin", 16 * 1024),
        file("small.bin", 4 * 1024)
    );
    let tree = tree_at(root.to_str().unwrap(), &kids);
    let view = ArenaView::new(&tree.0, &tree.1, root.clone());
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&view, &mocha, &classes);
    app.with_sources(Sources {
        index: Some((&index, 0)),
        ..Sources::of(&view)
    });
    let jobs: Jobs = Rc::default();
    let written: Rc<RefCell<Vec<Vec<u8>>>> = Rc::default();
    let opened: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
    let (kept, w, o) = (Rc::clone(&jobs), Rc::clone(&written), Rc::clone(&opened));
    app.with_effects(Effects {
        write: Box::new(move |bytes| {
            w.borrow_mut().push(bytes.to_vec());
            Ok(())
        }),
        open: Box::new(move |path| {
            o.borrow_mut().push(path.to_owned());
            Ok(())
        }),
        plan: Some(Box::new(move |job| {
            kept.borrow_mut().push(job);
            Ok(())
        })),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 200, 40);
    let (big, small) = (id_of(&view, "big.bin"), id_of(&view, "small.bin"));
    app.jump(big);
    press(&mut app, &mut terminal, &char('d'));
    assert_eq!(app.marked_ids(), [big]);
    fail_a_read(&index);
    // One rule for both: once a read of the saved copy has failed, the key
    // line says so, `d` marks nothing, `y` and `o` act on no path, and `D`
    // plans nothing, each saying why.
    let named = unreadable(&index);
    app.jump(small);
    for c in ['d', 'y', 'o'] {
        assert_eq!(press(&mut app, &mut terminal, &char(c)), Flow::Redraw);
        let line = key_line(&terminal);
        assert!(line.contains(&named), "{c}: {line}");
    }
    assert_eq!(app.marked_ids(), [big]);
    assert!(written.borrow().is_empty() && opened.borrow().is_empty());
    press(&mut app, &mut terminal, &char('D'));
    assert!(app.pane_open());
    assert!(jobs.borrow().is_empty(), "{:?}", job_paths(&jobs));
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("nothing was moved"), "{text}");
}

#[test]
fn p5_sec_20_i_says_why_when_a_read_fails_during_its_own() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    // Facts read at ids past the scan's last entry: the first read of
    // them, `i`'s own, fails, as a damaged page only `explain` reads would.
    app.with_sources(Sources {
        index: Some((&index, index.len())),
        ..Sources::of(&index)
    });
    let mut terminal = first_frame(&app, 200, 40);
    app.jump(id_of(&index, "big.bin"));
    assert!(!index.failed());
    press(&mut app, &mut terminal, &char('i'));
    assert!(index.failed());
    let text = text_of(terminal.backend().buffer());
    assert!(!text.contains("exact"), "{text}");
    // The pane's column cuts the read's own error short.
    assert!(
        text.lines()
            .any(|line| line.contains("explain") && line.contains("cannot read the saved scan")),
        "{text}"
    );
}

/// `index`, read as the viewer reads it, except that the first name read
/// after [`FailsMidPath::arm`] fails a read of `index` first, as a damaged
/// page met on the way up from an entry does: in the middle of the path a
/// key builds, after every check made before the key.
struct FailsMidPath<'a> {
    index: &'a Index,
    armed: Cell<bool>,
}

impl<'a> FailsMidPath<'a> {
    fn new(index: &'a Index) -> FailsMidPath<'a> {
        FailsMidPath {
            index,
            armed: Cell::new(false),
        }
    }

    fn arm(&self) {
        self.armed.set(true);
    }
}

impl TreeView for FailsMidPath<'_> {
    fn len(&self) -> u32 {
        self.index.len()
    }
    fn node(&self, id: u32) -> duscope_core::query::Node {
        self.index.node(id)
    }
    fn root_path(&self) -> &Path {
        self.index.root_path()
    }
    fn full_attrs(&self) -> bool {
        self.index.full_attrs()
    }
    fn name(&self, id: u32) -> std::borrow::Cow<'_, [u8]> {
        if self.armed.replace(false) {
            fail_a_read(self.index);
        }
        self.index.name(id)
    }
    fn child_dirs(&self, dir: u32) -> Vec<(u32, u32)> {
        self.index.child_dirs(dir)
    }
    fn as_index(&self) -> Option<(&Index, u32)> {
        self.index.as_index()
    }
}

#[test]
fn p5_sec_20_d_marks_nothing_when_its_own_path_meets_the_failed_read() {
    // `toggle` itself: the read of `dir`'s name, on the way up from
    // `dir/b.bin`, fails. The path it read would be cut short at the top
    // (`<root>/b.bin`), which a reload would carry onto another entry.
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let view = FailsMidPath::new(&index);
    let b = id_of(&index, "dir/b.bin");
    let mut marks = Marks::default();
    view.arm();
    let toggled = marks.toggle(&view, b);
    assert!(index.failed(), "the read did not fail inside d");
    let held: Vec<String> = marks
        .paths()
        .iter()
        .map(|path| String::from_utf8_lossy(path).into_owned())
        .collect();
    assert!(
        matches!(toggled, Toggled::Unread(_)),
        "{toggled:?}, holds {held:?}"
    );
    assert!(marks.is_empty(), "holds {held:?}");

    // Through the viewer, as the user presses it: every check made before
    // the key passes, and the read fails inside `d`'s own path.
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let view = FailsMidPath::new(&index);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 200, 40);
    app.jump(id_of(&index, "dir/b.bin"));
    assert!(!index.failed());
    view.arm();
    press(&mut app, &mut terminal, &char('d'));
    assert!(index.failed(), "the read did not fail inside d");
    assert_eq!(app.marked_ids(), Vec::<u32>::new());
    let line = key_line(&terminal);
    assert!(line.contains(&unreadable(&index)), "{line}");
}

#[test]
fn p5_sec_20_y_and_o_act_on_no_path_when_their_own_path_meets_the_failed_read() {
    for c in ['y', 'o'] {
        let env = TestEnv::new();
        let (_root, index) = on_disk(&env);
        let view = FailsMidPath::new(&index);
        let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
        let mut app = viewer_of(&view, &mocha, &classes);
        let written: Rc<RefCell<Vec<Vec<u8>>>> = Rc::default();
        let opened: Rc<RefCell<Vec<PathBuf>>> = Rc::default();
        let (w, o) = (Rc::clone(&written), Rc::clone(&opened));
        app.with_effects(Effects {
            write: Box::new(move |bytes| {
                w.borrow_mut().push(bytes.to_vec());
                Ok(())
            }),
            open: Box::new(move |path| {
                o.borrow_mut().push(path.to_owned());
                Ok(())
            }),
            ..Effects::default()
        });
        let mut terminal = first_frame(&app, 200, 40);
        app.jump(id_of(&index, "dir/b.bin"));
        view.arm();
        press(&mut app, &mut terminal, &char(c));
        assert!(index.failed(), "{c}: the read did not fail inside the key");
        // The path it read is `<root>/b.bin`: neither copied nor shown.
        assert!(written.borrow().is_empty(), "{c}: {:?}", written.borrow());
        assert!(opened.borrow().is_empty(), "{c}: {:?}", opened.borrow());
        let line = key_line(&terminal);
        assert!(line.contains(&unreadable(&index)), "{c}: {line}");
    }
}

#[test]
fn p5_sec_20_d_takes_a_mark_off_through_the_viewer_after_a_failed_read() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    let mut terminal = first_frame(&app, 200, 40);
    let big = id_of(&index, "big.bin");
    app.jump(big);
    press(&mut app, &mut terminal, &char('d'));
    assert_eq!(app.marked_ids(), [big]);
    fail_a_read(&index);
    // Through the viewer, as the user presses it: taking the mark off
    // reads nothing and is not refused (the selection is still `big`).
    assert_eq!(press(&mut app, &mut terminal, &char('d')), Flow::Redraw);
    assert_eq!(app.marked_ids(), Vec::<u32>::new());
}

#[test]
fn p5_sec_20_a_failed_read_the_plan_meets_stands_as_the_viewers() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    let written: Rc<RefCell<Vec<Vec<u8>>>> = Rc::default();
    let jobs: Jobs = Rc::default();
    let (w, kept) = (Rc::clone(&written), Rc::clone(&jobs));
    app.with_effects(Effects {
        write: Box::new(move |bytes| {
            w.borrow_mut().push(bytes.to_vec());
            Ok(())
        }),
        plan: Some(Box::new(move |job| {
            kept.borrow_mut().push(job);
            Ok(())
        })),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 200, 40);
    let (big, small) = (id_of(&index, "big.bin"), id_of(&index, "small.bin"));
    app.jump(big);
    press(&mut app, &mut terminal, &char('d'));
    press(&mut app, &mut terminal, &char('D'));
    assert_eq!(jobs.borrow().len(), 1);
    // The saved scan is gone from its path when the plan opens it: the
    // viewer's own connection reads on, and the plan's open fails. That
    // read returns its error rather than leaving entries empty; it is the
    // viewer's failed read all the same.
    fs::remove_file(index.file()).unwrap();
    let job = jobs.borrow_mut().remove(0);
    app.input(Input::Planned(job.run(&no_env)));
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("nothing was moved"), "{text}");
    press(&mut app, &mut terminal, &key(KeyCode::Esc));
    let named = "cannot read the saved scan: it is not a saved scan's file";
    let line = key_line(&terminal);
    assert!(line.contains(named), "{line}");
    // From then on, as after any failed read: `d` marks nothing, `y`
    // copies nothing, `D` plans nothing, each saying why.
    app.jump(small);
    for c in ['d', 'y'] {
        assert_eq!(press(&mut app, &mut terminal, &char(c)), Flow::Redraw);
        let line = key_line(&terminal);
        assert!(line.contains(named), "{c}: {line}");
    }
    assert_eq!(app.marked_ids(), [big]);
    assert!(written.borrow().is_empty());
    press(&mut app, &mut terminal, &char('D'));
    assert!(jobs.borrow().is_empty(), "{:?}", job_paths(&jobs));
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains(named), "{text}");
    assert!(root.join("big.bin").exists());
}

#[test]
fn p5_sec_20_the_key_just_pressed_keeps_its_notice_after_a_failed_read() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let packs: Vec<Pack> = ["mocha", "dracula"]
        .iter()
        .map(|n| Pack::named(n).unwrap())
        .collect();
    let mut app = viewer_of(&index, &mocha, &classes);
    app.with_packs(&packs);
    let mut terminal = first_frame(&app, 200, 40);
    app.jump(id_of(&index, "big.bin"));
    press(&mut app, &mut terminal, &char('d'));
    // `y` leaves the path on the key line until the next key: a read that
    // fails before then (here, in a frame a resize draws) waits for it.
    press(&mut app, &mut terminal, &char('y'));
    assert!(key_line(&terminal).contains("big.bin"));
    fail_a_read(&index);
    press(&mut app, &mut terminal, &Event::Resize(200, 40));
    assert!(key_line(&terminal).contains("big.bin"));
    let named = unreadable(&index);
    press(&mut app, &mut terminal, &char('j'));
    assert!(key_line(&terminal).contains(&named));
    // A rescan that fails says so, the remedy the key line points to
    // having failed; the failed read takes the line back at the next key.
    let draw = |app: &App<'_>, terminal: &mut Terminal<TestBackend>| {
        terminal
            .draw(|f| app.draw(f.area(), f.buffer_mut()))
            .unwrap();
    };
    app.input(Input::RescanFailed(
        "cannot write the index: read-only".to_owned(),
    ));
    draw(&app, &mut terminal);
    let line = key_line(&terminal);
    assert!(
        line.contains("rescan failed: cannot write the index"),
        "{line}"
    );
    assert!(!line.contains(&named), "{line}");
    press(&mut app, &mut terminal, &char('j'));
    assert!(key_line(&terminal).contains(&named));
    // Any key's own word: the theme `p` chose.
    press(&mut app, &mut terminal, &char('p'));
    let line = key_line(&terminal);
    assert!(line.contains("theme: dracula"), "{line}");
    press(&mut app, &mut terminal, &char('j'));
    assert!(key_line(&terminal).contains(&named));
    // Beside the filter's prompt: the failed read, then a refused glob's
    // reason, then the failed read again.
    press(&mut app, &mut terminal, &char('/'));
    assert!(key_line(&terminal).contains(&named));
    for c in "[a".chars() {
        press(&mut app, &mut terminal, &char(c));
    }
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    let line = key_line(&terminal);
    assert!(line.contains("not a filter"), "{line}");
    press(&mut app, &mut terminal, &key(KeyCode::Backspace));
    assert!(key_line(&terminal).contains(&named));
    press(&mut app, &mut terminal, &key(KeyCode::Esc));
    // The marks' count and the scan's warning never come before it.
    let line = key_line(&terminal);
    assert!(
        line.contains(&named) && !line.contains("1 marked"),
        "{line}"
    );
}

#[test]
fn p5_sec_20_a_late_plan_of_the_viewer_before_a_reload_fails_only_the_session() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mut app, jobs, mut terminal) = marked(&index, &mocha, &classes);
    // `D`, then `Esc`: the plan is given up on, and answers once `r`'s scan
    // has landed, on the channel the terminal session keeps.
    press(&mut app, &mut terminal, &char('D'));
    press(&mut app, &mut terminal, &key(KeyCode::Esc));
    let old = jobs.borrow_mut().remove(0);
    let carried = app.carry();
    drop(app);
    let mut app = viewer_of(&index, &mocha, &classes);
    app.restore(carried);
    let mut terminal = first_frame(&app, 120, 40);
    // Its read of the saved scan it was asked of fails. The reloaded viewer
    // shows a scan its own reads read well: it names no failure, and acts.
    fs::remove_file(index.file()).unwrap();
    app.input(Input::Planned(old.run(&no_env)));
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let line = key_line(&terminal);
    assert!(!line.contains("cannot read"), "{line}");
    app.jump(id_of(&index, "small.bin"));
    press(&mut app, &mut terminal, &char('d'));
    let line = key_line(&terminal);
    assert!(!line.contains("cannot read"), "{line}");
    assert_eq!(app.marked_ids().len(), 2);
    // The session still ends with that read, a saved scan it showed.
    let failed = app.take_failed_read().map(|e| e.to_string());
    assert!(
        failed
            .as_deref()
            .is_some_and(|e| e.contains("not a saved scan's file")),
        "{failed:?}"
    );
}

/// Overwrites the first 8 bytes of the one index page of the saved scan
/// `file` that holds a folder's name with `0xFF`, as a damaged page would:
/// the index of folders by name (`dirs_parent_name`), the only index of
/// names, whose root is its one page in a scan as small as [`on_disk`]'s.
/// A lookup through it then fails, the connection that read it keeps the
/// failure, and the entry reads as not in the scan.
fn damage_folders_by_name(file: &Path) {
    let bytes = fs::read(file).unwrap();
    let size = match u16::from_be_bytes([bytes[16], bytes[17]]) {
        1 => 65_536,
        n => usize::from(n),
    };
    // Page 1 holds the schema; an index's leaf page starts with 0x0A.
    let pages: Vec<usize> = (1..bytes.len() / size)
        .filter(|&n| {
            let page = &bytes[n * size..][..size];
            page[0] == 0x0A && page.windows(3).any(|w| w == b"dir")
        })
        .collect();
    assert_eq!(pages.len(), 1, "{pages:?}");
    let mut out = fs::OpenOptions::new().write(true).open(file).unwrap();
    let at = u64::try_from(pages[0] * size).unwrap();
    out.seek(SeekFrom::Start(at)).unwrap();
    out.write_all(&[0xFF; 8]).unwrap();
}

#[test]
fn p5_sec_20_a_plan_given_up_on_after_its_read_failed_keeps_that_read() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    // A repository holds the tree: the plan asks for the environment, for
    // git's configuration, once it has looked the mark up and walked it.
    fs::create_dir(root.join(".git")).unwrap();
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    let written: Rc<RefCell<Vec<Vec<u8>>>> = Rc::default();
    let jobs: Jobs = Rc::default();
    let (w, kept) = (Rc::clone(&written), Rc::clone(&jobs));
    app.with_effects(Effects {
        write: Box::new(move |bytes| {
            w.borrow_mut().push(bytes.to_vec());
            Ok(())
        }),
        plan: Some(Box::new(move |job| {
            kept.borrow_mut().push(job);
            Ok(())
        })),
        ..Effects::default()
    });
    let mut terminal = first_frame(&app, 200, 40);
    let (dir, small) = (id_of(&index, "dir"), id_of(&index, "small.bin"));
    app.jump(dir);
    press(&mut app, &mut terminal, &char('d'));
    press(&mut app, &mut terminal, &char('D'));
    let job = jobs.borrow_mut().remove(0);
    // The index of folders by name is damaged once the viewer has read what
    // it shows: the plan's own connection meets the damage looking the mark
    // up, keeps that read, and walks the folder as one made since the scan.
    damage_folders_by_name(index.file());
    // `Esc` lands after that, at the plan's first read of the environment:
    // the pane goes, and the plan, given up on, stops before it ends.
    let (app, terminal) = (RefCell::new(app), RefCell::new(terminal));
    let gave_up = Cell::new(false);
    let env_then_esc = |_: &str| -> Option<OsString> {
        if !gave_up.replace(true) {
            let esc = key(KeyCode::Esc);
            press(&mut app.borrow_mut(), &mut terminal.borrow_mut(), &esc);
        }
        None
    };
    let planned = job.run(&env_then_esc);
    let (mut app, mut terminal) = (app.into_inner(), terminal.into_inner());
    assert!(gave_up.get() && !app.pane_open());
    // The viewer's own connection read nothing damaged: the failed read is
    // the plan's, and the viewer keeps it as after any failed read.
    assert!(!index.failed());
    app.input(Input::Planned(planned));
    app.jump(small);
    press(&mut app, &mut terminal, &char('j'));
    let named = "cannot read the saved scan: ";
    for c in ['d', 'y'] {
        press(&mut app, &mut terminal, &char(c));
        let line = key_line(&terminal);
        assert!(line.contains(named), "{c}: {line}");
    }
    assert_eq!(app.marked_ids(), [dir]);
    assert!(written.borrow().is_empty());
    let failed = app.take_failed_read();
    assert!(
        matches!(failed, Some(CoreError::IndexCorrupt { .. })),
        "{failed:?}"
    );
}

#[test]
fn p5_tui_01_the_legend_shows_no_row_after_a_failed_read() {
    use duscope_treemap::cells::Color;
    use duscope_treemap::paint::LsColors;

    // The legend's rows of every mode are tallied as the viewer opens (and
    // `lscolors`' and `folder`'s when first shown): after a failed read,
    // each mode's legend is as empty as the map, not the rows tallied
    // before.
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    app.with_ls_colors(LsColors {
        executable: None,
        suffixes: vec![(".bin".to_owned(), Color::Rgb(1, 2, 3))],
    });
    let mut terminal = first_frame(&app, 120, 40);
    for _ in 0..5 {
        assert_eq!(press(&mut app, &mut terminal, &char('c')), Flow::Redraw);
        let (title, rows) = app.legend();
        assert!(!rows.is_empty(), "{title}: no row before the failed read");
    }
    fail_a_read(&index);
    for _ in 0..5 {
        assert_eq!(press(&mut app, &mut terminal, &char('c')), Flow::Redraw);
        let (title, rows) = app.legend();
        assert!(
            rows.is_empty(),
            "{title}: {} rows after the failed read",
            rows.len()
        );
    }
}

#[test]
fn p5_core_19_yes_makes_the_plan_again_and_a_mark_grown_meanwhile_moves_nothing() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let (mut app, jobs, mut terminal) = marked(&index, &mocha, &classes);
    press(&mut app, &mut terminal, &char('D'));
    land(&mut app, &mut terminal, &jobs);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("Type yes to move them to the Trash"),
        "{text}"
    );
    // A megabyte arrives while the question waits.
    let big = root.join("big.bin");
    let mut grown = fs::read(&big).unwrap();
    grown.extend(vec![6u8; 1024 * 1024]);
    fs::write(&big, &grown).unwrap();
    for c in ['y', 'e', 's'] {
        press(&mut app, &mut terminal, &char(c));
    }
    // `yes` measures again beside the viewer before anything moves.
    assert_eq!(
        press(&mut app, &mut terminal, &key(KeyCode::Enter)),
        Flow::Redraw
    );
    assert!(app.pane_open());
    assert_eq!(jobs.borrow().len(), 1);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("measuring 1 item again before the move…"),
        "{text}"
    );
    assert!(text.contains("Esc gives up, moving nothing"), "{text}");
    assert!(!text.contains("Type yes"), "{text}");
    land(&mut app, &mut terminal, &jobs);
    let text = text_of(terminal.backend().buffer());
    assert!(
        text.contains("while the question waited, what the plan frees went from "),
        "{text}"
    );
    assert!(!text.contains("Type yes"), "{text}");
    assert!(app.pane_open());
    assert_eq!(app.marked_ids(), [id_of(&index, "big.bin")]);
    assert_eq!(fs::read(&big).unwrap().len(), grown.len());
    // Nothing typed or `⏎` acts on it.
    for c in ['y', 'e', 's'] {
        assert_eq!(press(&mut app, &mut terminal, &char(c)), Flow::Wait);
    }
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    assert!(jobs.borrow().is_empty());
    assert_eq!(fs::read(&big).unwrap().len(), grown.len());
}

#[test]
fn p5_core_19_a_yes_that_cannot_measure_again_moves_nothing() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let mut marks = Marks::default();
    marks.toggle(&index, id_of(&index, "big.bin"));
    let mut pane = planned_pane(&marks, &index);
    assert!("yes".chars().all(|c| pane.typed(c)));
    assert_eq!(pane.answer(&iec), Answer::Confirmed);
    // No planner to make the plan again: the pane says so, and asks no
    // more.
    pane.check(None);
    let State::Unplanned(why) = &pane.state else {
        panic!("not unplanned: {:?}", pane.state);
    };
    assert_eq!(
        why,
        "the plan could not be made again before the move: the plan cannot be made here"
    );
    assert!(!pane.asks());
    assert_eq!(pane.moved(&iec), None);
    assert!(root.join("big.bin").exists());
}

#[test]
fn p5_core_19_a_plan_refusing_one_mark_takes_no_yes_and_starts_nothing() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    let mut marks = Marks::default();
    marks.toggle(&index, id_of(&index, "big.bin"));
    marks.toggle(&index, id_of(&index, "small.bin"));
    let mut pane = planned_pane(&marks, &index);
    // One of the two refused, the other one the plan would move.
    let State::Planned(plan) = &mut pane.state else {
        panic!("no plan: {:?}", pane.state);
    };
    plan.plan.items[0].action = "refused";
    plan.plan.items[0].reason = Some("mount_point");
    assert_eq!(plan.acting_count(), 1);
    let roles = Pack::named("mocha").unwrap().roles;
    let body = Body::planned(&plan.plan, 2, "", &iec, &roles);
    assert_eq!(body.answer, None);
    // Nothing typed counts, `yes⏎` is no answer, and nothing is measured
    // again or moved.
    for c in "yes".chars() {
        assert!(!pane.typed(c));
    }
    assert_eq!(pane.answer(&iec), Answer::Unasked);
    let started = Rc::new(Cell::new(0));
    let counted = Rc::clone(&started);
    let mut start: Planner<'_> = Box::new(move |_| {
        counted.set(counted.get() + 1);
        Ok(())
    });
    pane.check(Some(&mut start));
    assert_eq!(started.get(), 0);
    assert!(matches!(pane.state, State::Planned(_)), "{:?}", pane.state);
    assert_eq!(pane.moved(&iec), None);
    assert!(root.join("big.bin").exists() && root.join("small.bin").exists());
}

#[test]
fn p5_core_19_a_plan_made_again_given_up_on_after_its_read_failed_keeps_that_read() {
    let env = TestEnv::new();
    let (root, index) = on_disk(&env);
    // A repository holds the tree: a plan asks for the environment, for
    // git's configuration, once it has looked the mark up and walked it.
    fs::create_dir(root.join(".git")).unwrap();
    let (mocha, classes) = (Pack::named("mocha").unwrap(), classes());
    let mut app = viewer_of(&index, &mocha, &classes);
    let jobs = planning(&mut app);
    let mut terminal = first_frame(&app, 200, 40);
    let (dir, small) = (id_of(&index, "dir"), id_of(&index, "small.bin"));
    app.jump(dir);
    press(&mut app, &mut terminal, &char('d'));
    press(&mut app, &mut terminal, &char('D'));
    land(&mut app, &mut terminal, &jobs);
    let text = text_of(terminal.backend().buffer());
    assert!(text.contains("Type yes"), "{text}");
    for c in ['y', 'e', 's'] {
        press(&mut app, &mut terminal, &char(c));
    }
    press(&mut app, &mut terminal, &key(KeyCode::Enter));
    let job = jobs.borrow_mut().remove(0);
    // The index of folders by name is damaged while the plan is made again
    // after `yes`: its own connection meets the damage looking the mark up,
    // and keeps that read. `Esc` lands at its first read of the environment:
    // the pane goes, and the plan, given up on, stops before it ends, having
    // moved nothing.
    damage_folders_by_name(index.file());
    let (app, terminal) = (RefCell::new(app), RefCell::new(terminal));
    let gave_up = Cell::new(false);
    let env_then_esc = |_: &str| -> Option<OsString> {
        if !gave_up.replace(true) {
            let esc = key(KeyCode::Esc);
            press(&mut app.borrow_mut(), &mut terminal.borrow_mut(), &esc);
        }
        None
    };
    let planned = job.run(&env_then_esc);
    let (mut app, mut terminal) = (app.into_inner(), terminal.into_inner());
    assert!(gave_up.get() && !app.pane_open());
    assert!(!index.failed());
    // The read it failed is the viewer's all the same, as any plan's is.
    assert_eq!(app.input(Input::Planned(planned)), Flow::Redraw);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let named = "cannot read the saved scan: ";
    let line = key_line(&terminal);
    assert!(line.contains(named), "{line}");
    app.jump(small);
    press(&mut app, &mut terminal, &char('d'));
    let line = key_line(&terminal);
    assert!(line.contains(named), "{line}");
    assert_eq!(app.marked_ids(), [dir]);
    assert_eq!(app.session().moved_count, 0);
    assert!(root.join("dir").exists());
    let failed = app.take_failed_read();
    assert!(
        matches!(failed, Some(CoreError::IndexCorrupt { .. })),
        "{failed:?}"
    );
}

#[test]
#[should_panic(expected = "a test of the viewer reached the move of 0 items")]
fn p5_core_19_a_test_that_reaches_the_move_fails_there() {
    let env = TestEnv::new();
    let (_root, index) = on_disk(&env);
    let mut marks = Marks::default();
    marks.toggle(&index, id_of(&index, "big.bin"));
    let mut pane = planned_pane(&marks, &index);
    let State::Planned(plan) = &mut pane.state else {
        panic!("no plan");
    };
    // No item left, so nothing could move even past the guard.
    plan.plan.items.clear();
    let _ = super::trash(plan);
}
