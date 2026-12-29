//! P4-TUI-01: the viewer on ratatui's `TestBackend`. The harness draws the
//! app into a test terminal, feeds it events and compares the buffer, its
//! colours included, with a golden file; the events quit, redraw or wait;
//! and the background probe reads the terminal's answers.

use std::convert::Infallible;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use duscope_core::arena::Arena;
use duscope_core::interchange::import::{ImportFormat, import};
use duscope_core::query::{ArenaView, SizeKind};
use duscope_core::rollup::{RollUp, roll_up};
use duscope_core::rules::Classes;
use duscope_testkit::golden;
use duscope_treemap::cells::Depth;
use duscope_treemap::packs::Pack;
use duscope_treemap::paint::{ColorBy, Glyphs, PaintOpts};
use ratatui_core::backend::TestBackend;
use ratatui_core::terminal::Terminal;

use crate::term::parse_background;
use crate::{App, Background, Flow, run, snapshot};

/// The tree every buffer test draws: a few directories of different
/// classes, each holding one file, read from an ncdu export.
fn tree() -> (Arena, RollUp) {
    let mib = 1u64 << 20;
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/Users/alex"}"#);
    for (dir, file, size) in [
        ("Library", "store.db", 79 * mib),
        ("dev", "main.rs", 54 * mib),
        ("Music", "track.mp3", 21 * mib),
        ("Documents", "notes.pdf", 12 * mib),
        ("Downloads", "setup.zip", 9 * mib),
    ] {
        let _ = write!(
            json,
            r#",[{{"name":"{dir}"}},{{"name":"{file}","asize":{size},"dsize":{size}}}]"#
        );
    }
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    (arena, rollup)
}

/// The view of `tree`'s arena.
fn view(tree: &(Arena, RollUp)) -> ArenaView<'_> {
    ArenaView::new(&tree.0, &tree.1, PathBuf::from("/Users/alex"))
}

fn opts<'a>(pack: &'a Pack, classes: &'a Classes) -> PaintOpts<'a> {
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

fn app<'a>(view: &'a ArenaView<'a>, pack: &'a Pack, classes: &'a Classes) -> App<'a> {
    App::new(
        view,
        opts(pack, classes),
        Depth::TrueColor,
        Some(Path::new("/Users/alex")),
        "175 MiB · 5 files · 6 dirs".to_owned(),
        None,
    )
}

fn key(code: KeyCode, modifiers: KeyModifiers) -> Event {
    Event::Key(KeyEvent::new(code, modifiers))
}

fn char(c: char) -> Event {
    key(KeyCode::Char(c), KeyModifiers::NONE)
}

/// Runs `app` on a `w`×`h` test terminal, fed `events` in order.
fn run_on(app: &mut App<'_>, w: u16, h: u16, events: Vec<Event>) -> Terminal<TestBackend> {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    let mut events = events.into_iter();
    run(&mut terminal, app, || -> Result<Event, Infallible> {
        Ok(events.next().expect("the viewer asked past the last event"))
    })
    .unwrap();
    assert_eq!(events.next(), None, "the viewer quit early");
    terminal
}

#[test]
fn p4_tui_01_the_harness_snapshots_a_frame_with_its_styles() {
    let (tree, classes) = (tree(), Classes::vendored());
    let view = view(&tree);
    let mocha = Pack::named("mocha").unwrap();
    let mut app = app(&view, &mocha, &classes);
    // A key without a binding and a resize to the same size draw nothing
    // new; q quits.
    let events = vec![char('x'), Event::Resize(100, 30), char('q')];
    let terminal = run_on(&mut app, 100, 30, events);
    golden(
        "view_buffer_tree_100x30.snap",
        &snapshot(terminal.backend().buffer()),
    );
}

#[test]
fn p4_tui_01_a_resize_draws_at_the_new_size() {
    let (tree, classes) = (tree(), Classes::vendored());
    let view = view(&tree);
    let mocha = Pack::named("mocha").unwrap();
    let app = app(&view, &mocha, &classes);
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    for (w, h) in [(100, 30), (140, 45), (80, 24)] {
        terminal.backend_mut().resize(w, h);
        terminal
            .draw(|f| app.draw(f.area(), f.buffer_mut()))
            .unwrap();
        let text = snapshot(terminal.backend().buffer());
        let rows: Vec<&str> = text.lines().take(usize::from(h)).collect();
        assert_eq!(rows.len(), usize::from(h));
        assert!(
            rows.iter().all(|r| r.chars().count() == usize::from(w)),
            "{w}×{h}"
        );
        // The header on the top row, the map's pane from the third, the
        // key line on the last.
        assert!(rows[0].starts_with(" duscope "), "{w}×{h}:\n{text}");
        assert!(rows[2].starts_with('╭'), "{w}×{h}:\n{text}");
        assert!(
            rows[usize::from(h) - 1].trim().ends_with("q quit"),
            "{w}×{h}"
        );
    }
    // Made smaller than 80×24 while it runs, it asks for room.
    terminal.backend_mut().resize(79, 24);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let text = snapshot(terminal.backend().buffer());
    assert!(
        text.starts_with("duscope view needs at least 80×24; this terminal is 79×24"),
        "{text}"
    );
}

#[test]
fn p4_tui_01_q_and_ctrl_c_quit_a_resize_redraws_the_rest_waits() {
    let (tree, classes) = (tree(), Classes::vendored());
    let view = view(&tree);
    let mocha = Pack::named("mocha").unwrap();
    let mut app = app(&view, &mocha, &classes);
    assert_eq!(app.on(&char('q')), Flow::Quit);
    assert_eq!(
        app.on(&key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Flow::Quit
    );
    assert_eq!(app.on(&Event::Resize(120, 40)), Flow::Redraw);
    for event in [
        char('x'),
        char('Q'),
        key(KeyCode::Char('q'), KeyModifiers::ALT),
        key(KeyCode::Char('w'), KeyModifiers::NONE),
        key(KeyCode::Esc, KeyModifiers::ALT),
        Event::FocusGained,
    ] {
        assert_eq!(app.on(&event), Flow::Wait, "{event:?}");
    }
}

#[test]
fn p4_tui_01_a_late_background_answer_is_not_keys() {
    let (tree, classes) = (tree(), Classes::vendored());
    let view = view(&tree);
    let mocha = Pack::named("mocha").unwrap();
    let mut app = app(&view, &mocha, &classes);
    let open = key(KeyCode::Char(']'), KeyModifiers::ALT);
    // `ESC ] 11 ; rgb:…` after the probe stopped waiting, as crossterm
    // reads it: Alt-], the characters, then ST (Alt-\) or BEL (Ctrl-G).
    for end in [
        key(KeyCode::Char('\\'), KeyModifiers::ALT),
        key(KeyCode::Char('g'), KeyModifiers::CONTROL),
    ] {
        assert_eq!(app.on(&open), Flow::Wait);
        for c in "11;rgba:fafa/0b0b/c3c3/ffff".chars() {
            assert_eq!(app.on(&char(c)), Flow::Wait, "{c}");
        }
        assert_eq!(app.on(&end), Flow::Wait);
        assert_eq!(app.on(&char('q')), Flow::Quit);
    }
    // A key no answer holds ends it and counts: an Alt-] typed by hand
    // does not swallow the q after it, nor Ctrl-C.
    assert_eq!(app.on(&open), Flow::Wait);
    assert_eq!(app.on(&char('q')), Flow::Quit);
    assert_eq!(app.on(&open), Flow::Wait);
    assert_eq!(
        app.on(&key(KeyCode::Char('c'), KeyModifiers::CONTROL)),
        Flow::Quit
    );
}

#[test]
fn p4_tui_01_the_background_answer_names_dark_or_light() {
    let cases: [(&[u8], Option<Background>); 9] = [
        (b"\x1b]11;rgb:ffff/ffff/ffff\x1b\\", Some(Background::Light)),
        (b"\x1b]11;rgb:0000/0000/0000\x07", Some(Background::Dark)),
        // Mocha's base, Solarized light's, two digits a channel, rgba.
        (b"\x1b]11;rgb:1e1e/1e1e/2e2e\x1b\\", Some(Background::Dark)),
        (b"\x1b]11;rgb:fd/f6/e3\x07", Some(Background::Light)),
        (
            b"\x1b]11;rgba:ffff/ffff/ffff/ffff\x07",
            Some(Background::Light),
        ),
        // After other bytes, and before DA1's answer.
        (
            b"x\x1b]11;rgb:f/f/f\x07\x1b[?62;22c",
            Some(Background::Light),
        ),
        // DA1 alone, a cut answer, a colour name.
        (b"\x1b[?62;22c", None),
        (b"\x1b]11;rgb:ffff/ff", None),
        (b"\x1b]11;white\x07", None),
    ];
    for (bytes, expected) in cases {
        assert_eq!(
            parse_background(bytes),
            expected,
            "{}",
            bytes.escape_ascii()
        );
    }
}

#[test]
fn p4_tui_01_the_device_attributes_answer_ends_the_wait() {
    use crate::term::answered_da1;
    assert!(answered_da1(b"\x1b[?62;22c"));
    assert!(answered_da1(b"\x1b]11;rgb:0/0/0\x07\x1b[?1;2c"));
    assert!(!answered_da1(b"\x1b[?62;22"));
    assert!(!answered_da1(b"\x1b]11;rgb:0/0/0\x07"));
    assert!(!answered_da1(b"\x1b[?62;22R"));
}

#[test]
fn p4_tui_01_without_utf_8_the_frame_keeps_to_ascii() {
    let (tree, classes) = (tree(), Classes::vendored());
    let view = view(&tree);
    let mocha = Pack::named("mocha").unwrap();
    let opts = PaintOpts {
        glyphs: Glyphs::Ascii,
        ..opts(&mocha, &classes)
    };
    let app = App::new(
        &view,
        opts,
        Depth::TrueColor,
        Some(Path::new("/Users/alex")),
        "175 MiB · 5 files · 6 dirs".to_owned(),
        Some("warning: a · b".to_owned()),
    );
    let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let text = snapshot(terminal.backend().buffer());
    let screen = text.split("--- styles").next().unwrap();
    assert!(screen.is_ascii(), "{screen}");
    assert!(screen.contains("175 MiB - 5 files - 6 dirs"), "{screen}");
    assert!(screen.contains("warning: a - b"), "{screen}");
    terminal.backend_mut().resize(79, 24);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
    let text = snapshot(terminal.backend().buffer());
    assert!(text.starts_with("duscope view needs at least 80x24; this terminal is 79x24"));
}

#[test]
fn p4_tui_01_a_wide_character_is_drawn_only_whole() {
    use duscope_treemap::cells::CellBuffer;
    use ratatui_core::buffer::Buffer;
    use ratatui_core::layout::Rect;
    // 写 whole at 0–1; at 2 a 写 whose right half a border painted over.
    let mut cells = CellBuffer::new(4, 1);
    for (x, ch) in [(0, '写'), (1, '\0'), (2, '写'), (3, '│')] {
        cells.get_mut(x, 0).unwrap().ch = ch;
    }
    let area = Rect::new(0, 0, 4, 1);
    let mut buf = Buffer::empty(area);
    crate::app::copy(&cells, Depth::TrueColor, area, &mut buf);
    let symbols: Vec<&str> = (0..4).map(|x| buf[(x, 0)].symbol()).collect();
    assert_eq!(symbols, ["写", " ", " ", "│"]);
}

#[test]
fn p4_tui_01_colours_follow_the_static_maps_depths() {
    use crate::app::color;
    use duscope_treemap::cells::Color;
    use ratatui_core::style::Color as Shown;
    let red = Color::Rgb(0xf3, 0x8b, 0xa8);
    assert_eq!(color(red, Depth::TrueColor), Shown::Rgb(0xf3, 0x8b, 0xa8));
    assert_eq!(
        color(red, Depth::Ansi256),
        Shown::Indexed(red.to_256().unwrap())
    );
    // On 16 colours the nearest of the eight basic ones, as the static map
    // writes it (`31`, red; `37`, white for a light grey).
    assert_eq!(color(Color::Rgb(200, 30, 40), Depth::Ansi16), Shown::Red);
    assert_eq!(color(Color::Rgb(200, 200, 200), Depth::Ansi16), Shown::Gray);
    assert_eq!(color(Color::Ansi(12), Depth::Ansi16), Shown::LightBlue);
    assert_eq!(color(red, Depth::None), Shown::Reset);
    assert_eq!(color(Color::Reset, Depth::TrueColor), Shown::Reset);
}

#[test]
fn p5_map_01_the_viewer_draws_emoji_names_as_wide_as_they_are_counted() {
    use unicode_width::UnicodeWidthStr as _;
    let mib = 1u64 << 20;
    let mut json = String::from(r#"[1,2,{"progname":"ncdu"},[{"name":"/e"}"#);
    // Each emoji right against the letters after it, so a cell lost
    // behind it would show.
    for (dir, size) in [
        ("\u{2764}\u{fe0f}love", 30 * mib),
        ("\u{2600}\u{fe0f}sun", 25 * mib),
        ("\u{1f44d}\u{1f3fd}up", 20 * mib),
        ("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}kin", 15 * mib),
    ] {
        let _ = write!(
            json,
            r#",[{{"name":"{dir}"}},{{"name":"f","asize":{size},"dsize":{size}}}]"#
        );
    }
    json.push_str("]]");
    let mut arena = import(json.as_bytes(), Some(ImportFormat::Ncdu))
        .unwrap()
        .arena;
    let rollup = roll_up(&mut arena);
    let view = ArenaView::new(&arena, &rollup, PathBuf::from("/e"));
    let (mocha, classes) = (Pack::named("mocha").unwrap(), Classes::vendored());
    let mut app = App::new(
        &view,
        opts(&mocha, &classes),
        Depth::TrueColor,
        Some(Path::new("/e")),
        "90 MiB · 4 files · 5 dirs".to_owned(),
        None,
    );
    let terminal = run_on(&mut app, 100, 30, vec![char('q')]);
    let buffer = terminal.backend().buffer();
    let mut screen = String::new();
    for y in 0..30 {
        // The row as the frame diff writes it: a symbol two columns wide
        // covers the cell after it, which must be the painter's right half.
        let mut x = 0;
        while x < 100 {
            let symbol = buffer[(x, y)].symbol();
            let width = symbol.width();
            assert!(width <= 2, "{symbol:?} at {x},{y}");
            if width == 2 {
                assert!(x + 1 < 100, "{symbol:?} at the edge, row {y}");
                assert_eq!(buffer[(x + 1, y)].symbol(), " ", "{symbol:?} at {x},{y}");
            }
            screen.push_str(symbol);
            x += u16::try_from(width.max(1)).unwrap();
        }
        screen.push('\n');
    }
    for name in [
        "\u{2764}love",
        "\u{2600}sun",
        "\u{1f44d}up",
        "\u{1f468}\\x200d",
    ] {
        assert!(screen.contains(name), "{name} not in\n{screen}");
    }
}

/// [`app`], under a name a test's own `app` does not hide.
fn viewer<'a>(view: &'a ArenaView<'a>, pack: &'a Pack, classes: &'a Classes) -> App<'a> {
    app(view, pack, classes)
}

/// The bottom row of `terminal`'s screen: the key line.
fn key_line(terminal: &Terminal<TestBackend>) -> String {
    let buffer = terminal.backend().buffer();
    let y = buffer.area.height - 1;
    (0..buffer.area.width)
        .map(|x| buffer[(x, y)].symbol())
        .collect()
}

/// Draws `app`'s frame on `terminal` at `w`×`h`, as a resize does.
fn resized(app: &mut App<'_>, terminal: &mut Terminal<TestBackend>, w: u16, h: u16) {
    terminal.backend_mut().resize(w, h);
    assert_eq!(app.on(&Event::Resize(w, h)), Flow::Redraw);
    terminal
        .draw(|f| app.draw(f.area(), f.buffer_mut()))
        .unwrap();
}

#[test]
fn p5_tui_02_a_key_the_prompt_ignores_redraws_when_it_clears_a_message() {
    use crate::Input;
    use crate::cursor::tests::{first_frame, press};

    let (tree, classes) = (tree(), Classes::vendored());
    let view = view(&tree);
    let mocha = Pack::named("mocha").unwrap();
    for ignored in [
        key(KeyCode::Left, KeyModifiers::NONE),
        key(KeyCode::Tab, KeyModifiers::NONE),
        key(KeyCode::Home, KeyModifiers::NONE),
        key(KeyCode::F(5), KeyModifiers::NONE),
        key(KeyCode::Char('x'), KeyModifiers::CONTROL),
    ] {
        // `/`, `[`, `⏎`: no glob, and why beside the prompt.
        let mut app = viewer(&view, &mocha, &classes);
        let mut terminal = first_frame(&app, 100, 30);
        for c in ['/', '['] {
            press(&mut app, &mut terminal, &char(c));
        }
        press(
            &mut app,
            &mut terminal,
            &key(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert!(key_line(&terminal).contains("not a filter"));
        // A key the prompt ignores clears it, and the screen shows that.
        assert_eq!(
            press(&mut app, &mut terminal, &ignored),
            Flow::Redraw,
            "{ignored:?}"
        );
        let line = key_line(&terminal);
        assert!(!line.contains("not a filter"), "{ignored:?}: {line}");
        assert!(line.contains("[▌"), "{ignored:?}: the prompt stays: {line}");
        // With nothing left to clear it changes nothing.
        assert_eq!(app.on(&ignored), Flow::Wait, "{ignored:?}");
        // A rescan's failure said while the prompt is open goes the same way.
        assert_eq!(
            app.input(Input::RescanFailed("the tree has gone".to_owned())),
            Flow::Redraw
        );
        terminal
            .draw(|f| app.draw(f.area(), f.buffer_mut()))
            .unwrap();
        assert!(key_line(&terminal).contains("rescan failed"));
        assert_eq!(
            press(&mut app, &mut terminal, &ignored),
            Flow::Redraw,
            "{ignored:?}"
        );
        let line = key_line(&terminal);
        assert!(!line.contains("rescan failed"), "{ignored:?}: {line}");
    }
}

#[test]
fn p5_tui_02_below_80_by_24_only_q_ctrl_c_and_the_help_act() {
    use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};

    use crate::cursor::tests::{first_frame, press};

    let (tree, classes) = (tree(), Classes::vendored());
    let view = view(&tree);
    let mocha = Pack::named("mocha").unwrap();
    let ctrl_c = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let mouse = |kind| {
        Event::Mouse(MouseEvent {
            kind,
            column: 10,
            row: 10,
            modifiers: KeyModifiers::NONE,
        })
    };
    // With no frame drawn yet the keys act, as the tests of each key that
    // draw nothing rely on.
    let mut app = viewer(&view, &mocha, &classes);
    let first = app.selected();
    let up = key(KeyCode::Backspace, KeyModifiers::NONE);
    assert_eq!(app.on(&up), Flow::Redraw);
    assert_ne!(app.selected(), first);

    // A frame drawn at 70×20 is the line asking for room: the keys, the
    // wheel, a click and a paste that would act on what it does not show do
    // nothing.
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 70, 20);
    let first = app.selected();
    for event in [
        up.clone(),
        char('G'),
        char('j'),
        char('d'),
        char('D'),
        char('/'),
        char('z'),
        char('2'),
        char('i'),
        char('c'),
        key(KeyCode::Down, KeyModifiers::NONE),
        key(KeyCode::Enter, KeyModifiers::NONE),
        key(KeyCode::Tab, KeyModifiers::NONE),
        key(KeyCode::Esc, KeyModifiers::NONE),
        Event::Paste("*.db".to_owned()),
        mouse(MouseEventKind::ScrollDown),
        mouse(MouseEventKind::ScrollUp),
        mouse(MouseEventKind::Down(MouseButton::Left)),
    ] {
        assert_eq!(
            press(&mut app, &mut terminal, &event),
            Flow::Wait,
            "{event:?}"
        );
    }
    assert_eq!(app.selected(), first);
    assert!(app.marked_ids().is_empty());
    assert!(!app.pane_open());
    assert!(!app.facts_open());
    assert_eq!(app.zoom_root(), 0);
    assert_eq!(app.tab_label(), "treemap");
    // `?` opens the help and closes it; `q` and Ctrl-C quit.
    assert_eq!(press(&mut app, &mut terminal, &char('?')), Flow::Redraw);
    assert_eq!(press(&mut app, &mut terminal, &char('?')), Flow::Redraw);
    assert_eq!(app.on(&char('q')), Flow::Quit);
    assert_eq!(app.on(&ctrl_c), Flow::Quit);
    // Made larger again, the keys act.
    resized(&mut app, &mut terminal, 100, 30);
    assert_eq!(press(&mut app, &mut terminal, &up), Flow::Redraw);
    assert_ne!(app.selected(), first);

    // With the filter prompt open, made smaller: `q` and `?` would be its
    // text, and nothing is typed into a prompt the screen does not show;
    // Ctrl-C quits. Made larger, the prompt is as it was.
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 100, 30);
    for c in ['/', 'a'] {
        press(&mut app, &mut terminal, &char(c));
    }
    resized(&mut app, &mut terminal, 70, 20);
    for event in [
        char('q'),
        char('?'),
        char('b'),
        key(KeyCode::Backspace, KeyModifiers::NONE),
        key(KeyCode::Enter, KeyModifiers::NONE),
        key(KeyCode::Esc, KeyModifiers::NONE),
        Event::Paste("*.db".to_owned()),
    ] {
        assert_eq!(
            press(&mut app, &mut terminal, &event),
            Flow::Wait,
            "{event:?}"
        );
    }
    assert_eq!(app.on(&ctrl_c), Flow::Quit);
    resized(&mut app, &mut terminal, 100, 30);
    let line = key_line(&terminal);
    assert!(line.contains(" a▌"), "{line}");
    assert!(app.filter.is_none());
}

#[test]
fn p5_tui_02_below_80_by_24_the_mark_pane_takes_only_ctrl_c() {
    use crate::cursor::tests::{first_frame, press};

    let (tree, classes) = (tree(), Classes::vendored());
    let view = view(&tree);
    let mocha = Pack::named("mocha").unwrap();
    let ctrl_c = key(KeyCode::Char('c'), KeyModifiers::CONTROL);
    // With the mark pane open, made smaller: `q` and `?` would be its
    // answer; nothing is typed, `Esc` does not close it; Ctrl-C quits.
    let mut app = viewer(&view, &mocha, &classes);
    let mut terminal = first_frame(&app, 100, 30);
    for c in ['d', 'D'] {
        press(&mut app, &mut terminal, &char(c));
    }
    assert!(app.pane_open());
    resized(&mut app, &mut terminal, 70, 20);
    for event in [
        char('q'),
        char('?'),
        char('y'),
        key(KeyCode::Enter, KeyModifiers::NONE),
        key(KeyCode::Esc, KeyModifiers::NONE),
    ] {
        assert_eq!(
            press(&mut app, &mut terminal, &event),
            Flow::Wait,
            "{event:?}"
        );
    }
    assert!(app.pane_open());
    assert_eq!(app.on(&ctrl_c), Flow::Quit);
}
