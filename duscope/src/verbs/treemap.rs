//! The static treemap `scan` draws on a terminal (or with `--treemap
//! always`): the theme, the colour depth and the glyphs decided from the
//! flags and the environment, the frame painted by `duscope-treemap`. With
//! `--treemap pixels` (the `pixels` feature) the map above the frame's
//! lines is drawn in pixels where the terminal answers the probe.

use std::ffi::OsString;
use std::io::{self, IsTerminal};
use std::path::Path;

use duscope_core::envelope::Warning;
use duscope_core::query::{self, ByTypeQuery, Filters, TreeView, timegrammar};
use duscope_core::rules::{Class, Classes};
use duscope_treemap::cells::{CellBuffer, Color, Depth};
use duscope_treemap::columns;
use duscope_treemap::packs::Pack;
use duscope_treemap::paint::{ColorBy, Footer, Glyphs, LsColors, PaintOpts, frame, truncate};
use duscope_treemap::pixels::{self, Pixels};

use super::scan::{self, Scanned};
use super::{Exit, Failure};
use crate::cli::{ColorBy as ColorByArg, MinTile, ScanArgs, Theme, TreemapWhen};
use crate::out::{Output, stderr_line};

/// The size assumed when stdout is not a terminal (`--treemap always`).
const DEFAULT_SIZE: (u16, u16) = (80, 24);

/// How the map looks: settled from the flags and the environment before
/// the scan, so a flag the map refuses is refused without scanning.
pub struct Style {
    pack: Pack,
    depth: Depth,
    glyphs: Glyphs,
    /// `LS_COLORS`, read when `--color-by lscolors` asks for it.
    ls_colors: LsColors,
    /// `--treemap pixels`.
    pixels: bool,
}

/// What `--treemap pixels` draws the map with.
pub(super) enum Drawing {
    /// The terminal's image protocol.
    Pixels(Pixels),
    /// Cells, and why.
    Cells(&'static str),
}

/// The variables the map's look depends on, read once, so the decisions
/// can be tested with any values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct MapEnv {
    /// `COLORTERM`.
    colorterm: Option<String>,
    /// `COLORFGBG`.
    colorfgbg: Option<String>,
    /// The first of `LC_ALL`, `LC_CTYPE` and `LANG` that is set and not
    /// empty.
    locale: Option<String>,
    /// `LS_COLORS`.
    ls_colors: Option<String>,
    /// Whether the terminal's background is light, as its answer to the
    /// viewer's OSC 11 question tells it; `None` where it was not asked or
    /// did not answer, and for the static map, which never asks.
    light: Option<bool>,
}

impl MapEnv {
    /// Reads the variables through `get` (`std::env::var_os` in the
    /// binary).
    fn read(get: impl Fn(&str) -> Option<OsString>) -> MapEnv {
        let value = |name: &str| get(name).map(|v| v.to_string_lossy().into_owned());
        MapEnv {
            colorterm: value("COLORTERM"),
            colorfgbg: value("COLORFGBG"),
            locale: ["LC_ALL", "LC_CTYPE", "LANG"]
                .iter()
                .find_map(|name| value(name).filter(|v| !v.is_empty())),
            ls_colors: value("LS_COLORS"),
            light: None,
        }
    }

    /// Whether the background is light: as `COLORFGBG` names it (`…;7` or
    /// `…;15`), else as the terminal answered the viewer.
    fn light_background(&self) -> bool {
        match &self.colorfgbg {
            Some(v) => v
                .rsplit(';')
                .next()
                .is_some_and(|bg| bg == "7" || bg == "15"),
            None => self.light == Some(true),
        }
    }

    /// Whether `COLORTERM` promises 24-bit colour.
    fn truecolor(&self) -> bool {
        matches!(self.colorterm.as_deref(), Some("truecolor" | "24bit"))
    }

    /// Whether the locale speaks UTF-8.
    fn utf8(&self) -> bool {
        self.locale.as_deref().is_some_and(|v| {
            let v = v.to_ascii_lowercase();
            v.contains("utf-8") || v.contains("utf8")
        })
    }
}

/// The viewer's style (`view`, `scan -i`): the static map's, except that
/// with neither `--theme` nor `COLORFGBG` the terminal's answer to OSC 11
/// (`light`) picks the light pack or Mocha.
pub(super) fn viewer_style(
    theme_arg: Option<&Theme>,
    color: bool,
    light: Option<bool>,
) -> Result<Style, Failure> {
    let env = MapEnv {
        light,
        ..MapEnv::read(|name| std::env::var_os(name))
    };
    styled(theme_arg, color, &env)
}

/// Whether the viewer's colours wait on the terminal's background: no
/// `--theme` (nor `DUSCOPE_THEME`, nor the configuration's), colour on, and
/// no `COLORFGBG`.
pub(super) fn asks_background(theme_arg: Option<&Theme>, color: bool) -> bool {
    theme_arg.is_none() && color && std::env::var_os("COLORFGBG").is_none()
}

impl Style {
    /// How the viewer paints the map in this style: `color_by`, `depth`,
    /// `min_tile` and `pool_files` as `scan`'s flags of those names say.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn paint_opts<'a>(
        &'a self,
        color_by: Option<ColorByArg>,
        depth: Option<u32>,
        min_tile: Option<MinTile>,
        pool_files: bool,
        size: query::SizeKind,
        now: i64,
        classes: &'a Classes,
    ) -> PaintOpts<'a> {
        PaintOpts {
            pack: &self.pack,
            color_by: match color_by {
                None | Some(ColorByArg::Type) => ColorBy::Type,
                Some(ColorByArg::Folder) => ColorBy::Folder,
                Some(ColorByArg::Level) => ColorBy::Level,
                Some(ColorByArg::Age) => ColorBy::Age,
                Some(ColorByArg::Lscolors) => ColorBy::LsColors(self.ls_colors.clone()),
            },
            glyphs: self.glyphs,
            depth,
            min_tile: match min_tile {
                None | Some(MinTile::One) => 1,
                Some(MinTile::Two) => 2,
                Some(MinTile::Four) => 4,
            },
            pool_files,
            size,
            now,
            classes,
        }
    }

    /// The colours the terminal shows.
    pub(super) fn depth(&self) -> Depth {
        self.depth
    }

    /// The packs `p` cycles through in the viewer: this style's, then the
    /// built-in ones.
    pub(super) fn packs(&self) -> Vec<Pack> {
        let mut packs = vec![self.pack.clone()];
        packs.extend(
            duscope_treemap::packs::NAMES
                .iter()
                .filter(|name| **name != self.pack.name)
                .filter_map(|name| Pack::named(name)),
        );
        packs
    }

    /// `LS_COLORS`, as the viewer's `lscolors` colour mode reads it.
    pub(super) fn ls_colors(&self) -> LsColors {
        self.ls_colors.clone()
    }
}

/// The map's style for `args`: refuses `--treemap pixels` in a build
/// without the `pixels` feature (`not_compiled`) and a theme that is
/// neither a pack nor a readable theme file (`usage`).
pub fn style(args: &ScanArgs, output: &Output) -> Result<Style, Failure> {
    let pixels = args.treemap == Some(TreemapWhen::Pixels);
    if pixels && !pixels::COMPILED {
        return Err(not_compiled());
    }
    let env = MapEnv::read(|name| std::env::var_os(name));
    Ok(Style {
        pixels,
        ..styled(args.theme.as_ref(), output.color, &env)?
    })
}

/// The style for the theme as given (by `--theme`, `DUSCOPE_THEME` or the
/// configuration file): one that cannot be read is refused, named as it
/// was given.
fn styled(given: Option<&Theme>, color: bool, env: &MapEnv) -> Result<Style, Failure> {
    decide(given.map(|theme| &theme.name), color, env).map_err(|why| match given {
        Some(theme) => theme.refused(&why),
        // Without a theme there is nothing to read, and nothing to refuse.
        None => Failure::new(Exit::Usage, "usage", why),
    })
}

/// `--treemap pixels` in a build without the `pixels` feature.
fn not_compiled() -> Failure {
    Failure::new(
        Exit::Usage,
        "not_compiled",
        "--treemap pixels needs the pixels feature, which this build does not have",
    )
    .hint(
        "Install with cargo install duscope --features pixels on Rust 1.90 or later, or run duscope scan --treemap always for the cell map",
    )
}

/// What `--treemap pixels` draws the map in `style` with: the terminal's
/// image protocol, asked for now; or cells, where the map goes to a file
/// (`-o`), where stdin and stdout are not both a terminal (the probe asks
/// on one and reads the answer on the other), where the colours are off
/// or the terminal's own (a picture has colours, and none of the
/// terminal's), inside tmux (where the probe would run `tmux` and turn on
/// an option of the pane: [`pixels::inside_tmux`]), and where the terminal
/// answers none of the protocols.
pub(super) fn pixels(style: &Style, output: &Output) -> Result<Drawing, Failure> {
    if output.file.is_some() {
        return Ok(Drawing::Cells("the map is written to a file"));
    }
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        return Ok(Drawing::Cells("stdin and stdout are not both a terminal"));
    }
    if colourless(&style.pack) {
        return Ok(Drawing::Cells(
            "a picture is drawn in a theme's colours, and the map's colours are off or the terminal's own",
        ));
    }
    if pixels::inside_tmux(|name| std::env::var_os(name)) {
        return Ok(Drawing::Cells(
            "inside tmux the probe would turn on tmux's allow-passthrough option",
        ));
    }
    match pixels::probe() {
        Ok(Some(found)) => Ok(Drawing::Pixels(found)),
        Ok(None) => Ok(Drawing::Cells(
            "the terminal answered no Kitty graphics, Sixel or iTerm2 probe",
        )),
        // The probe fails only in a build without the feature.
        Err(_) => Err(not_compiled()),
    }
}

/// Whether `pack` draws without colours of its own: `no-color` shades by
/// depth and `terminal-native` takes the terminal's sixteen.
fn colourless(pack: &Pack) -> bool {
    pack.shades || pack.name == "terminal-native"
}

/// The style from `--theme`, whether what people read is coloured, and
/// the environment: the theme is read (and a bad one refused) even when
/// colour is off, which draws with `no-color`; the colour depth follows
/// the pack and `COLORTERM`, the glyphs the locale. What is wrong with the
/// theme is the error, for the caller, which knows where it was given, to
/// say.
fn decide(theme_arg: Option<&OsString>, color: bool, env: &MapEnv) -> Result<Style, String> {
    let themed = theme(theme_arg, env)?;
    let pack = if color { themed } else { named("no-color") };
    let depth = if pack.shades {
        Depth::None
    } else if pack.name == "terminal-native" {
        Depth::Ansi16
    } else if env.truecolor() {
        Depth::TrueColor
    } else {
        Depth::Ansi256
    };
    Ok(Style {
        pack,
        depth,
        glyphs: if env.utf8() {
            Glyphs::Unicode
        } else {
            Glyphs::Ascii
        },
        ls_colors: ls_colors(env.ls_colors.as_deref().unwrap_or_default()),
        pixels: false,
    })
}

/// The colours of a picture (`render`): the pack `--theme` names; else the
/// first of `DUSCOPE_THEME`'s (`theme_arg`, not typed) and the
/// configuration file's (`configured`) that names one with colours, or
/// Mocha, a picture having no terminal behind it to suit; and `LS_COLORS`,
/// for `--color-by lscolors`. A theme that is neither a pack nor a theme
/// file is refused wherever it was given, as `scan` refuses it; a pack
/// without colours of its own (`terminal-native`, `no-color`), set for the
/// terminal, is passed over, and refused only where `--theme` names it.
pub(super) fn picture(
    theme_arg: Option<&Theme>,
    configured: Option<&Theme>,
) -> Result<(Pack, LsColors), Failure> {
    let env = MapEnv::read(|name| std::env::var_os(name));
    let mut pack = None;
    for given in theme_arg.into_iter().chain(configured) {
        let read = theme(Some(&given.name), &env).map_err(|why| given.refused(&why))?;
        if given.typed() || !colourless(&read) {
            pack = Some(read);
            break;
        }
    }
    let pack = pack.unwrap_or_else(|| named("mocha"));
    if colourless(&pack) {
        return Err(Failure::new(
            Exit::Usage,
            "usage",
            format!(
                "--theme {} takes its colours from a terminal, which a picture has not",
                pack.name
            ),
        )
        .hint("Run duscope render with --theme mocha, tokyo-night, dracula, gruvbox, light or a theme file"));
    }
    Ok((
        pack,
        ls_colors(env.ls_colors.as_deref().unwrap_or_default()),
    ))
}

/// Draws the treemap of `scanned` in `style`.
pub fn draw(
    scanned: &Scanned,
    args: &ScanArgs,
    output: &Output,
    style: &Style,
    saved: Option<(&str, &Path)>,
) -> Result<(), Failure> {
    // The static map reads stdout's size, so a pipe under --treemap always
    // gets the default; the viewer reads the terminal's through crossterm,
    // which its frames are drawn at.
    let (columns, rows) = duscope_walk::terminal_size().unwrap_or(DEFAULT_SIZE);
    let classes = super::query::classes(
        args.walk.classes_extra.as_deref(),
        "[classes] extra",
        args.walk.classes_extra_at.as_deref(),
    )?;
    let size = scan::size_kind(&args.walk);
    let opts = style.paint_opts(
        args.color_by,
        args.depth,
        args.min_tile,
        args.pool_files,
        size,
        timegrammar::now(),
        &classes,
    );
    let view = scanned.view();
    let block = scan::scan_block(
        scanned,
        &args.walk,
        size,
        Some(super::source::LISTED_EXCLUDED),
    );
    // The next commands name the tree as it was given, unless it is the
    // current directory.
    let here = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .is_ok_and(|cwd| cwd == scanned.root);
    let root = (!here).then(|| scanned.root_as_given.to_string_lossy().into_owned());
    // A terminal without UTF-8 gets ASCII separators.
    let dot = match opts.glyphs {
        Glyphs::Unicode => "·",
        Glyphs::Ascii => "-",
    };
    let warnings = scan::warnings_saved(scanned, saved);
    let footer = Footer {
        legend: legend(&view, &classes, size),
        summary: scan::footer(&block, scanned, output).replace('·', dot),
        warning: frame_warning(&warnings),
        next: next_line(root.as_deref(), dot, columns),
    };
    let buffer = frame(&view, &opts, &footer, columns, rows);
    // In pixels, the map above the frame's four lines, where it has them
    // (not below 60×12, where the frame is the summary alone). A build
    // without the feature compiles none of it.
    let map_rows = buffer.height().saturating_sub(4);
    let in_pixels = if pixels::COMPILED && style.pixels && map_rows > 0 {
        let drawn = match pixels(style, output)? {
            Drawing::Pixels(found) => found
                .map(&view, &opts, columns, map_rows)
                .map_err(|e| e.to_string()),
            Drawing::Cells(why) => Err(why.to_owned()),
        };
        drawn
            .inspect_err(|why| log::warn!("--treemap pixels: {why}, so the map is drawn in cells"))
            .ok()
    } else {
        None
    };
    match in_pixels {
        Some(map) => {
            let mut text = map.to_ansi();
            text.push_str(&rows_from(&buffer, map_rows).to_ansi(style.depth));
            output.bytes(text.as_bytes())?;
        }
        None => output.bytes(buffer.to_ansi(style.depth).as_bytes())?,
    }
    // The frame has room for one warning; the others follow on stderr, as
    // every other format writes them.
    for warning in warnings.iter().skip(1) {
        stderr_line(&format!("warning: {}", warning.message));
        if let Some(hint) = &warning.hint {
            stderr_line(&format!("hint: {hint}"));
        }
    }
    Ok(())
}

/// The rows of `buffer` from `from` down.
fn rows_from(buffer: &CellBuffer, from: u16) -> CellBuffer {
    let mut rows = CellBuffer::new(buffer.width(), buffer.height().saturating_sub(from));
    for y in 0..rows.height() {
        for x in 0..rows.width() {
            if let (Some(&cell), Some(slot)) = (buffer.get(x, from + y), rows.get_mut(x, y)) {
                *slot = cell;
            }
        }
    }
    rows
}

/// The frame's warning row: the first warning, and how many more follow
/// on stderr.
pub(super) fn frame_warning(warnings: &[Warning]) -> Option<String> {
    let first = warnings.first()?;
    Some(match warnings.len() - 1 {
        0 => format!("warning: {}", first.message),
        more => format!("warning: {} (+{more} more below)", first.message),
    })
}

/// The `next` line: `top`, `by-type` and `stale` of the same tree, each
/// with `root` (shell-quoted) when the tree is not the current directory;
/// the ones after the first that do not fit in `width` columns, as the
/// frame draws them, are left out rather than cut. The first is cut where
/// it does not fit, ending in `…`, so a cut command never reads as whole.
/// `dot`, the separator, is the frame's: `·`, or `-` without UTF-8, where
/// the line is measured as ASCII glyphs draw it.
fn next_line(root: Option<&str>, dot: &str, width: u16) -> String {
    let glyphs = if dot.is_ascii() {
        Glyphs::Ascii
    } else {
        Glyphs::Unicode
    };
    let ascii = glyphs == Glyphs::Ascii;
    let width = usize::from(width);
    let arg = root
        .map(|r| format!(" {}", shell_quote(r)))
        .unwrap_or_default();
    let commands = [
        format!("duscope top --depth 2{arg}"),
        format!("duscope by-type{arg}"),
        format!("duscope stale{arg}"),
    ];
    let line = format!("next: {}", commands[0]);
    if columns(&line, ascii) > width {
        return truncate(&line, width, glyphs);
    }
    let mut line = line;
    for command in &commands[1..] {
        let more = format!(" {dot} {command}");
        if columns(&line, ascii) + columns(&more, ascii) > width {
            break;
        }
        line.push_str(&more);
    }
    line
}

/// `text` as one word for a POSIX shell: as it is when it holds only
/// characters no shell treats specially, single-quoted otherwise, each
/// single quote in it as `'"'"'` (the quoted part closed, the quote in
/// double quotes, the next part opened), so that the word holds a backslash
/// only where `text` does. The word pastes as it is, as the JSON `next`
/// gives it. A line drawn for people escapes it again as names are shown, a
/// backslash as `\\` and a control or reordering character as `\x` and its
/// code: for a `text` holding one of those the line shows a command that
/// pastes as another path (README.md says so).
pub(super) fn shell_quote(text: &str) -> String {
    let plain = !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "@%+=:,./_-".contains(c));
    if plain {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', r#"'"'"'"#))
    }
}

/// Each class's share of the scan, largest first, `other` last.
pub(super) fn legend(
    view: &(impl TreeView + ?Sized),
    classes: &Classes,
    size: query::SizeKind,
) -> Vec<(Class, f64)> {
    let page = query::by_type(
        view,
        &ByTypeQuery {
            classes,
            examples: 0,
            filters: Filters::default(),
            limit: None,
            size,
            sort: query::SortKey::Size,
            reverse: false,
        },
    );
    page.entries
        .iter()
        .filter_map(|e| {
            Class::ALL
                .into_iter()
                .find(|c| c.as_str() == e.class)
                .map(|c| (c, e.pct_of_root))
        })
        .collect()
}

/// The pack `--theme` names, or the theme file it names; without one, the
/// light pack on a light terminal (`COLORFGBG`) and Mocha otherwise. The
/// error says what is wrong with the theme, starting with its name; the
/// caller says where it was given (`--theme`, `DUSCOPE_THEME` or the
/// configuration file), so that each is refused alike.
fn theme(arg: Option<&OsString>, env: &MapEnv) -> Result<Pack, String> {
    let Some(arg) = arg else {
        return Ok(named(if env.light_background() {
            "light"
        } else {
            "mocha"
        }));
    };
    let text = arg.to_string_lossy();
    if let Some(pack) = Pack::named(&text) {
        return Ok(pack);
    }
    let contents = std::fs::read_to_string(arg)
        .map_err(|e| format!("{text}: not a theme name, and the file cannot be read: {e}"))?;
    Pack::from_toml(&contents, &text).map_err(|e| e.to_string())
}

fn named(name: &str) -> Pack {
    Pack::named(name).unwrap_or_else(Pack::mocha)
}

/// What `--color-by lscolors` reads of `LS_COLORS`: `ex=` and every
/// `*suffix=` entry with a foreground colour (8, 16, 256 or 24-bit). The
/// other keys (`di=`, `ln=`, `fi=`, …) are left to the pack.
fn ls_colors(spec: &str) -> LsColors {
    let mut table = LsColors::default();
    for entry in spec.split(':') {
        let Some((pattern, codes)) = entry.split_once('=') else {
            continue;
        };
        let Some(color) = foreground(codes) else {
            continue;
        };
        if pattern == "ex" {
            table.executable = Some(color);
        } else if let Some(suffix) = pattern.strip_prefix('*').filter(|s| !s.is_empty()) {
            table.suffixes.push((suffix.to_ascii_lowercase(), color));
        }
    }
    table
}

/// The foreground colour in an SGR code list.
fn foreground(codes: &str) -> Option<Color> {
    let codes: Vec<u16> = codes.split(';').filter_map(|c| c.parse().ok()).collect();
    let mut i = 0;
    let mut color = None;
    while i < codes.len() {
        match codes[i] {
            n @ 30..=37 => color = u8::try_from(n - 30).ok().map(Color::Ansi),
            n @ 90..=97 => color = u8::try_from(n - 90 + 8).ok().map(Color::Ansi),
            38 if codes.get(i + 1) == Some(&5) => {
                color = codes
                    .get(i + 2)
                    .and_then(|&n| u8::try_from(n).ok())
                    .map(from_256);
                i += 2;
            }
            38 if codes.get(i + 1) == Some(&2) => {
                let c = |k: usize| codes.get(i + k).and_then(|&v| u8::try_from(v).ok());
                color = Some(Color::Rgb(c(2)?, c(3)?, c(4)?));
                i += 4;
            }
            _ => {}
        }
        i += 1;
    }
    color
}

/// One of the 256 xterm colours as a colour.
fn from_256(n: u8) -> Color {
    match n {
        0..=15 => Color::Ansi(n),
        16..=231 => {
            const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let i = usize::from(n - 16);
            Color::Rgb(LEVELS[i / 36], LEVELS[i / 6 % 6], LEVELS[i % 6])
        }
        _ => {
            let grey = 8 + 10 * (n - 232);
            Color::Rgb(grey, grey, grey)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::{
        MapEnv, Warning, decide, foreground, frame_warning, from_256, ls_colors, next_line,
        shell_quote,
    };
    use duscope_treemap::cells::{Color, Depth};
    use duscope_treemap::paint::Glyphs;

    /// The environment of `vars`, as the binary would read it.
    fn env(vars: &[(&str, &str)]) -> MapEnv {
        MapEnv::read(|name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| OsString::from(v))
        })
    }

    #[test]
    fn p1_map_02_ls_colors_codes_become_colours() {
        assert_eq!(foreground("01;31"), Some(Color::Ansi(1)));
        assert_eq!(foreground("1;94"), Some(Color::Ansi(12)));
        assert_eq!(foreground("38;5;196"), Some(Color::Rgb(255, 0, 0)));
        assert_eq!(foreground("38;2;1;2;3"), Some(Color::Rgb(1, 2, 3)));
        assert_eq!(foreground("01"), None);
        assert_eq!(from_256(244), Color::Rgb(128, 128, 128));
    }

    #[test]
    fn p1_map_02_ls_colors_takes_executables_and_suffixes() {
        let table = ls_colors(
            "di=01;34:ln=01;36:ex=01;32:*.png=38;5;196:*.TXT=01;34:*.tar.gz=01;31:*README=33:*.bad=01:*=31",
        );
        assert_eq!(table.executable, Some(Color::Ansi(2)));
        let red = Color::Rgb(255, 0, 0);
        assert_eq!(table.of(b"photo.png", None), Some(red));
        // Case does not matter, and a longer suffix is a suffix like any.
        assert_eq!(table.of(b"notes.txt", None), Some(Color::Ansi(4)));
        assert_eq!(table.of(b"src.tar.gz", None), Some(Color::Ansi(1)));
        assert_eq!(table.of(b"README", None), Some(Color::Ansi(3)));
        assert_eq!(table.of(b"FOO_README", None), Some(Color::Ansi(3)));
        // ex= comes before the suffixes for a file with an execute bit;
        // without a mode (a basic scan) a file is not known to be one.
        assert_eq!(table.of(b"run.png", Some(0o755)), Some(Color::Ansi(2)));
        assert_eq!(table.of(b"run.png", Some(0o644)), Some(red));
        assert_eq!(table.of(b"run", None), None);
        // An entry without a foreground colour, or an empty suffix, is
        // left out; the last matching suffix wins.
        assert_eq!(table.of(b"x.bad", None), None);
        let later = ls_colors("*.png=31:*png=32");
        assert_eq!(later.of(b"a.png", None), Some(Color::Ansi(2)));
        assert_eq!(ls_colors(""), super::LsColors::default());
    }

    #[test]
    fn p1_map_02_colorfgbg_picks_the_light_pack_on_a_light_background() {
        let pack = |vars: &[(&str, &str)]| decide(None, true, &env(vars)).unwrap().pack.name;
        // `fg;bg`: a background of 7 or 15 is light.
        assert_eq!(pack(&[("COLORFGBG", "0;15")]), "light");
        assert_eq!(pack(&[("COLORFGBG", "0;default;7")]), "light");
        assert_eq!(pack(&[("COLORFGBG", "15;0")]), "mocha");
        assert_eq!(pack(&[]), "mocha");
        assert_eq!(pack(&[("COLORFGBG", "garbage")]), "mocha");
        assert_eq!(pack(&[("COLORFGBG", "")]), "mocha");
        // --theme wins over the background; without colour, no-color.
        let dracula = OsString::from("dracula");
        let light = env(&[("COLORFGBG", "0;15")]);
        assert_eq!(
            decide(Some(&dracula), true, &light).unwrap().pack.name,
            "dracula"
        );
        assert_eq!(
            decide(Some(&dracula), false, &light).unwrap().pack.name,
            "no-color"
        );
    }

    #[test]
    fn p1_map_02_colorterm_and_the_pack_set_the_colour_depth() {
        let depth = |theme: Option<&str>, color: bool, vars: &[(&str, &str)]| {
            let theme = theme.map(OsString::from);
            decide(theme.as_ref(), color, &env(vars)).unwrap().depth
        };
        assert_eq!(
            depth(None, true, &[("COLORTERM", "truecolor")]),
            Depth::TrueColor
        );
        assert_eq!(
            depth(None, true, &[("COLORTERM", "24bit")]),
            Depth::TrueColor
        );
        assert_eq!(depth(None, true, &[("COLORTERM", "yes")]), Depth::Ansi256);
        assert_eq!(depth(None, true, &[]), Depth::Ansi256);
        let truecolor = [("COLORTERM", "truecolor")];
        assert_eq!(
            depth(Some("terminal-native"), true, &truecolor),
            Depth::Ansi16
        );
        assert_eq!(depth(Some("no-color"), true, &truecolor), Depth::None);
        assert_eq!(depth(None, false, &truecolor), Depth::None);
    }

    #[test]
    fn p1_map_02_a_locale_without_utf8_draws_ascii() {
        let glyphs = |vars: &[(&str, &str)]| decide(None, true, &env(vars)).unwrap().glyphs;
        assert_eq!(glyphs(&[("LANG", "en_US.UTF-8")]), Glyphs::Unicode);
        assert_eq!(glyphs(&[("LC_CTYPE", "de_DE.utf8")]), Glyphs::Unicode);
        // LC_ALL, then LC_CTYPE, then LANG: the first set and not empty.
        assert_eq!(
            glyphs(&[("LC_ALL", "C"), ("LANG", "en_US.UTF-8")]),
            Glyphs::Ascii
        );
        assert_eq!(
            glyphs(&[("LC_ALL", ""), ("LC_CTYPE", "C.UTF-8"), ("LANG", "C")]),
            Glyphs::Unicode
        );
        assert_eq!(glyphs(&[("LANG", "POSIX")]), Glyphs::Ascii);
        assert_eq!(glyphs(&[]), Glyphs::Ascii);
        // LS_COLORS is read with the rest.
        let style = decide(None, true, &env(&[("LS_COLORS", "ex=32")])).unwrap();
        assert_eq!(style.ls_colors.executable, Some(Color::Ansi(2)));
    }

    #[test]
    fn p1_map_02_next_commands_are_runnable_and_fit() {
        // In the scanned directory, no path is needed.
        assert_eq!(
            next_line(None, "·", 80),
            "next: duscope top --depth 2 · duscope by-type · duscope stale"
        );
        // Elsewhere the path as given, quoted for the shell.
        assert_eq!(
            next_line(Some("../my photos"), "-", 120),
            "next: duscope top --depth 2 '../my photos' - duscope by-type '../my photos' - duscope stale '../my photos'"
        );
        // What does not fit is left out, never cut; the first stays.
        let long = "/Volumes/Archive/projects/2026/clients";
        let line = next_line(Some(long), "·", 80);
        assert_eq!(line, format!("next: duscope top --depth 2 {long}"));
        assert_eq!(
            next_line(None, "·", 50),
            "next: duscope top --depth 2 · duscope by-type"
        );
        assert_eq!(shell_quote("it's"), r#"'it'"'"'s'"#);
        assert_eq!(shell_quote("/tmp/a-b_c.d"), "/tmp/a-b_c.d");
        assert_eq!(shell_quote(""), "''");
    }

    #[test]
    fn p5_map_01_the_next_line_is_measured_in_columns() {
        use duscope_treemap::columns;
        // Nine wide characters: by-type no longer fits in 80 columns,
        // though it would in 80 characters.
        let wide = "写真写真写真写真写";
        let line = next_line(Some(wide), "·", 80);
        assert_eq!(line, format!("next: duscope top --depth 2 '{wide}'"));
        assert_eq!(columns(&line, false), 48);
        // A first command too long for the row is cut visibly.
        let long = "写".repeat(40);
        let line = next_line(Some(&long), "·", 60);
        assert_eq!(columns(&line, false), 60);
        assert!(line.ends_with('…'), "{line}");
        // A control character is drawn as its escape, four columns.
        let line = next_line(Some("a\nb"), "·", 60);
        assert_eq!(line, "next: duscope top --depth 2 'a\nb'");
        assert_eq!(columns(&next_line(Some("a\nb"), "·", 63), false), 63);
        // Without UTF-8 each wide character is one `?`, and the cut ends
        // in `~`.
        let line = next_line(Some(wide), "-", 80);
        assert_eq!(
            line,
            format!("next: duscope top --depth 2 '{wide}' - duscope by-type '{wide}'")
        );
        assert!(next_line(Some(&long), "-", 40).ends_with('~'));
    }

    #[test]
    fn p5_cli_09_a_quoted_word_holds_a_backslash_only_where_the_text_does() {
        for text in ["it's", "'", "''", "a'b c", "x'\"y", "$HOME's", "\'"] {
            let word = shell_quote(text);
            assert_eq!(
                word.matches('\\').count(),
                text.matches('\\').count(),
                "{text}: {word}"
            );
            assert!(word.starts_with('\'') && word.ends_with('\''), "{word}");
        }
        assert_eq!(shell_quote("'"), r#"''"'"''"#);
    }

    #[test]
    fn p1_map_02_the_frame_shows_one_warning_and_counts_the_rest() {
        let warning = |code: &'static str, message: &str| Warning {
            code,
            message: message.to_owned(),
            count: None,
            hint: None,
        };
        assert_eq!(frame_warning(&[]), None);
        let partial = warning("partial_read", "2 directories could not be read");
        assert_eq!(
            frame_warning(std::slice::from_ref(&partial)).as_deref(),
            Some("warning: 2 directories could not be read")
        );
        let mounts = warning("mounts_excluded", "1 mount was not entered");
        assert_eq!(
            frame_warning(&[partial, mounts]).as_deref(),
            Some("warning: 2 directories could not be read (+1 more below)")
        );
    }
}
