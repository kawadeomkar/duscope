//! Tables for people, and file names made safe to show them.

use std::borrow::Cow;
use std::fmt::Write as _;

use super::{Row, Units};

/// A table for people: a heading line, then a line per row. Every column
/// but the last is right-aligned; the last, the path, is not padded.
pub fn table<T: Row>(rows: &[T], units: Units, size_kind: &str, color: bool) -> String {
    let cells: Vec<Vec<String>> = rows.iter().map(|row| row.cells(units, size_kind)).collect();
    grid(T::COLUMNS, &cells, color)
}

/// [`table`]'s layout of `cells` under the headings `columns`.
pub fn grid(columns: &[&str], cells: &[Vec<String>], color: bool) -> String {
    let last = columns.len().saturating_sub(1);
    let widths: Vec<usize> = (0..last)
        .map(|c| {
            cells
                .iter()
                .map(|row| row[c].chars().count())
                .chain([columns[c].chars().count()])
                .max()
                .unwrap_or(0)
        })
        .collect();
    let line = |row: &[&str]| {
        let mut out = String::new();
        for (c, cell) in row.iter().enumerate() {
            if c < last {
                let _ = write!(out, "{cell:>width$}  ", width = widths[c]);
            } else {
                out.push_str(cell);
            }
        }
        out
    };
    let mut out = line(columns);
    if color {
        out = format!("\x1b[1m{out}\x1b[0m");
    }
    out.push('\n');
    for row in cells {
        let row: Vec<&str> = row.iter().map(String::as_str).collect();
        out.push_str(&line(&row));
        out.push('\n');
    }
    out
}

/// `value`, a value a message names, between double quotes, as it is: the
/// line that shows the message to people shows it by [`printable`]'s rule
/// (`"a\x1bb"`), as it shows every other text, once; JSON carries it as
/// data. Rust's debug quoting (`{:?}`) would show it in a second notation
/// (`\u{1b}`), its backslashes doubled again.
pub fn quoted(value: &str) -> String {
    format!("\"{value}\"")
}

/// `text` as people are shown it: each character [`escaped`] names as its
/// escape, `\x` and its code point in hex (`\x1b`, `\x9b`, `\x202e`), so a
/// file name can neither move the cursor nor change colours, nor reorder,
/// hide or break the text around it; and a backslash as `\\`, so that no
/// name passes for an escape (a name holding the four characters `\x1b`
/// shows as `\\x1b`). `--plain` writes each field by this rule too.
pub fn printable(text: &str) -> Cow<'_, str> {
    if !text.chars().any(|c| c == '\\' || escaped(c)) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        if c == '\\' {
            out.push_str("\\\\");
        } else if escaped(c) {
            let _ = write!(out, "\\x{:02x}", u32::from(c));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Whether people are shown `c` as its escape ([`printable`]): a control
/// character (C0, DEL, C1), which a terminal acts on; a bidirectional
/// formatting character, which reorders the text after it (U+061C,
/// U+200E-U+200F, U+202A-U+202E, U+2066-U+2069); a zero-width space or
/// joiner, which hides between two characters (U+200B-U+200D, U+2060,
/// U+FEFF); or a line or paragraph separator (U+2028, U+2029). The MCP
/// server's text block (`duscope_mcp::tools::printable`) and the treemap
/// (`duscope_treemap`'s `width.rs`) escape the same characters.
fn escaped(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{061c}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'
                | '\u{2066}'..='\u{2069}'
                | '\u{feff}'
        )
}

#[cfg(test)]
mod tests {
    use std::borrow::Cow;

    use super::{escaped, printable};

    #[test]
    fn p1_cli_02_control_characters_are_escaped_for_people() {
        assert_eq!(printable("plain.txt"), "plain.txt");
        assert_eq!(
            printable("escape-\x1b[31mred\x1b[0m.txt"),
            "escape-\\x1b[31mred\\x1b[0m.txt"
        );
        assert_eq!(printable("tab\there\u{9b}"), "tab\\x09here\\x9b");
    }

    #[test]
    fn p5_cli_13_bidi_zero_width_and_separators_are_escaped_for_people() {
        // A right-to-left override makes `invoice<RLO>fdp.exe` read as
        // `invoiceexe.pdf`.
        assert_eq!(printable("invoice\u{202e}fdp.exe"), "invoice\\x202efdp.exe");
        for (c, shown) in [
            ('\u{7f}', "\\x7f"),
            ('\u{80}', "\\x80"),
            ('\u{9f}', "\\x9f"),
            ('\u{61c}', "\\x61c"),
            ('\u{200b}', "\\x200b"),
            ('\u{200c}', "\\x200c"),
            ('\u{200d}', "\\x200d"),
            ('\u{200e}', "\\x200e"),
            ('\u{200f}', "\\x200f"),
            ('\u{2028}', "\\x2028"),
            ('\u{2029}', "\\x2029"),
            ('\u{202a}', "\\x202a"),
            ('\u{202e}', "\\x202e"),
            ('\u{2060}', "\\x2060"),
            ('\u{2066}', "\\x2066"),
            ('\u{2069}', "\\x2069"),
            ('\u{feff}', "\\xfeff"),
        ] {
            assert!(escaped(c), "{c:?}");
            assert_eq!(printable(&format!("a{c}b")), format!("a{shown}b"), "{c:?}");
        }
        // What only draws stays: accents (decomposed too), wide characters,
        // emoji with their presentation selector, the neighbours of each
        // escaped range, quotes, and a no-break space.
        for text in [
            "Beyonce\u{301} résumé.mp3",
            "写真フォルダ",
            "\u{2764}\u{fe0f} love letters.txt",
            "\u{a0}\u{a1}\u{200a}\u{2010}\u{2027}\u{202f}\u{205f}\u{2061}\u{2065}\u{206a}\u{fefe}",
            "it's \"a\"",
        ] {
            assert!(matches!(printable(text), Cow::Borrowed(_)), "{text:?}");
        }
    }

    #[test]
    fn p5_cli_13_a_backslash_shows_doubled_so_no_name_passes_for_an_escape() {
        // A name holding the four characters `\x1b`, and one holding ESC,
        // read apart.
        assert_eq!(printable("a\\x1b"), "a\\\\x1b");
        assert_eq!(printable("a\x1b"), "a\\x1b");
        assert_eq!(printable("it's \"a\" \\name"), "it's \"a\" \\\\name");
        assert_eq!(printable("\\\\"), "\\\\\\\\");
    }

    #[test]
    fn p5_cli_13_the_command_line_and_the_mcp_server_escape_the_same_characters() {
        let mut escapes = 0;
        for c in (0..=u32::from(char::MAX)).filter_map(char::from_u32) {
            let text = c.to_string();
            let shown = printable(&text);
            assert_eq!(shown, duscope_mcp::tools::printable(&text), "{c:?}");
            escapes += usize::from(matches!(shown, Cow::Owned(_)));
        }
        // C0 and DEL (33), C1 (32), the 19 others, and the backslash.
        assert_eq!(escapes, 33 + 32 + 19 + 1);
    }

    /// The treemap draws a name in the same escapes, over every code point:
    /// a character the command line shows as its escape takes as many
    /// columns as the escape has characters, and any other takes at most
    /// the two of a wide glyph.
    #[test]
    fn p5_test_08a_the_treemap_and_the_command_line_escape_the_same_characters() {
        for c in (0..=u32::from(char::MAX)).filter_map(char::from_u32) {
            let text = c.to_string();
            let columns = duscope_treemap::columns(&text, false);
            match printable(&text) {
                Cow::Owned(shown) => assert_eq!(columns, shown.chars().count(), "{c:?}"),
                Cow::Borrowed(_) => assert!(columns <= 2, "{c:?}: {columns} columns"),
            }
        }
    }
}
