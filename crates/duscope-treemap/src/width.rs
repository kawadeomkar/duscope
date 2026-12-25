//! Names as the map prints them: how many terminal columns a character
//! takes, and text made safe to show.
//!
//! A control character, a bidirectional formatting one that would reorder
//! what follows it, a zero-width space or joiner that would hide between two
//! characters, or a line or paragraph separator, is shown as its escape
//! (`\x1b`, `\x202e`, `\x200b`), and a backslash as `\\`, as the table
//! output shows them, so a file name cannot move the cursor, set the window
//! title, break a row, or pass for another name or an escape. Widths are
//! `unicode-width`'s, from the Unicode tables of every script: a combining
//! mark rides on the glyph before it (macOS keeps names decomposed: `e` then
//! U+0301), and an East Asian wide character or emoji takes two columns.
//! Under ASCII glyphs every other non-ASCII character is `?`.
//!
//! A glyph is drawn as wide as it is counted, by a terminal that measures
//! each character alone and by one (or ratatui) that measures the sequence:
//! a character that would make the sequence wider or narrower than its
//! glyph is left out. So an emoji variation selector that widens a
//! text-style character (`❤` U+FE0F) or narrows an emoji (`⌚` U+FE0E) is
//! dropped, and so is a skin-tone modifier on the emoji before it (`👍🏽`
//! shows `👍`); the zero-width joiner of an emoji sequence is shown as its
//! escape, so no sequence joins.

use std::fmt::Write as _;

use unicode_width::{UnicodeWidthChar as _, UnicodeWidthStr as _};

/// One glyph: a character and the combining marks on it (`'\0'` where
/// there are none), one column wide or two.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Glyph {
    pub(crate) ch: char,
    pub(crate) marks: [char; 2],
    pub(crate) wide: bool,
}

impl Glyph {
    fn narrow(ch: char) -> Glyph {
        Glyph {
            ch,
            marks: ['\0'; 2],
            wide: false,
        }
    }

    /// The columns it takes.
    pub(crate) fn columns(self) -> usize {
        if self.wide { 2 } else { 1 }
    }

    /// The glyph as a terminal is given it: the character, then its marks.
    pub(crate) fn text(self) -> String {
        let mut text = String::from(self.ch);
        text.extend(self.marks.iter().filter(|&&m| m != '\0'));
        text
    }

    /// Whether `c` after the glyph would change the width of the sequence
    /// a terminal measures whole: a variation selector that turns a
    /// text-style character into an emoji or back, a skin-tone modifier
    /// on the emoji it tones.
    fn reshaped_by(self, c: char) -> bool {
        let mut text = self.text();
        let alone = text.width();
        text.push(c);
        text.width() != alone + char_width(c)
    }
}

/// `text` as glyphs; `ascii` keeps them to ASCII.
pub(crate) fn glyphs(text: &str, ascii: bool) -> Vec<Glyph> {
    sourced(text, ascii).into_iter().map(|(_, g)| g).collect()
}

/// `text` as glyphs, each with the byte offset in `text` of the character
/// it shows (an escape's glyphs share their character's).
fn sourced(text: &str, ascii: bool) -> Vec<(usize, Glyph)> {
    let mut out: Vec<(usize, Glyph)> = Vec::with_capacity(text.len());
    for (at, c) in text.char_indices() {
        if c == '\\' {
            out.extend(['\\'; 2].map(|c| (at, Glyph::narrow(c))));
            continue;
        }
        if escaped(c) {
            let mut escape = String::new();
            let _ = write!(escape, "\\x{:02x}", u32::from(c));
            out.extend(escape.chars().map(|c| (at, Glyph::narrow(c))));
            continue;
        }
        // The glyph `c` would change, under Unicode glyphs.
        let last = out.last_mut().filter(|_| !ascii).map(|(_, g)| g);
        match char_width(c) {
            0 => {
                // A mark with nothing before it, a third mark, a mark that
                // would change the glyph's width, or any mark under ASCII
                // glyphs is left out.
                if let Some(last) = last
                    && !last.reshaped_by(c)
                    && let Some(slot) = last.marks.iter_mut().find(|m| **m == '\0')
                {
                    *slot = c;
                }
            }
            // A skin-tone modifier toning the emoji before it is left out:
            // the emoji is shown untoned.
            _ if is_modifier(c) && last.as_deref().is_some_and(|g| g.reshaped_by(c)) => {}
            _ if ascii && !c.is_ascii() => out.push((at, Glyph::narrow('?'))),
            2 => out.push((
                at,
                Glyph {
                    wide: true,
                    ..Glyph::narrow(c)
                },
            )),
            _ => out.push((at, Glyph::narrow(c))),
        }
    }
    out
}

/// The columns `text` takes.
pub fn columns(text: &str, ascii: bool) -> usize {
    glyphs(text, ascii).iter().map(|g| g.columns()).sum()
}

/// `text` in pieces a cut may fall between, each with the columns it takes:
/// a character drawn as a glyph (or an escape) with the characters after
/// it that ride on it or are left out beside it. Each piece is a range of
/// bytes of `text`; together they cover it.
pub(crate) fn pieces(text: &str, ascii: bool) -> Vec<(std::ops::Range<usize>, usize)> {
    let mut pieces: Vec<(std::ops::Range<usize>, usize)> = Vec::new();
    let mut last = None;
    for (at, glyph) in sourced(text, ascii) {
        match pieces.last_mut() {
            Some((_, columns)) if last == Some(at) => *columns += glyph.columns(),
            Some((range, _)) => {
                range.end = at;
                pieces.push((at..text.len(), glyph.columns()));
            }
            // Marks before the first glyph go with it.
            None => pieces.push((0..text.len(), glyph.columns())),
        }
        last = Some(at);
    }
    pieces
}

/// Whether `c` is an emoji skin-tone modifier (Fitzpatrick types 1-2 to 6).
fn is_modifier(c: char) -> bool {
    matches!(c, '\u{1f3fb}'..='\u{1f3ff}')
}

/// Whether `c` is shown as its escape: a control character, a line or
/// paragraph separator, a bidirectional formatting character, or a
/// zero-width space or joiner; the characters the command line's tables
/// show as escapes.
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

/// The columns `c` takes in a terminal: 0 for a combining mark or another
/// zero-width character, 2 for an East Asian wide or fullwidth character
/// or an emoji, 1 otherwise (a control character, which is shown as its
/// escape, included).
pub(crate) fn char_width(c: char) -> usize {
    c.width().unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;
    use unicode_width::UnicodeWidthStr as _;

    use super::{char_width, columns, glyphs, pieces};

    #[test]
    fn p1_map_02_widths_count_columns_not_characters() {
        // Decomposed é: two characters, one column.
        assert_eq!(
            columns("Beyonce\u{301} re\u{301}sume\u{301}.mp3", false),
            18
        );
        assert_eq!(columns("写真フォルダ", false), 12);
        assert_eq!(columns("🎵 song", false), 7);
        assert_eq!(char_width('a'), 1);
        assert_eq!(char_width('\u{200d}'), 0);
        // The marks of every script ride on their base: Tamil, Telugu,
        // Malayalam, Kannada, Gujarati, Sinhala, Tibetan, Myanmar, Khmer.
        assert_eq!(columns("தமிழ்", false), 4);
        for name in ["తె", "ക്", "ಕ್", "ક્", "ක්", "ཀྱ", "က်", "ក្"]
        {
            assert_eq!(columns(name, false), 1, "{name}");
        }
    }

    #[test]
    fn p1_map_02_control_characters_show_as_escapes() {
        let shown: String = glyphs("evil\x1b]0;PWNED\x07\n\u{202e}x", false)
            .iter()
            .map(|g| g.ch)
            .collect();
        assert_eq!(shown, "evil\\x1b]0;PWNED\\x07\\x0a\\x202ex");
        // Marks ride on the glyph before them; ASCII glyphs drop them and
        // show other non-ASCII characters as `?`.
        let marked = glyphs("e\u{301}", false);
        assert_eq!((marked.len(), marked[0].marks[0]), (1, '\u{301}'));
        let ascii: String = glyphs("e\u{301}·写", true).iter().map(|g| g.ch).collect();
        assert_eq!(ascii, "e??");
    }

    #[test]
    fn p5_cli_13_zero_width_characters_and_backslashes_show_as_escapes() {
        // Each zero-width space or joiner, which would ride unseen on the
        // character before it, is its escape, column by column.
        for (c, escape) in [
            ('\u{200b}', "\\x200b"),
            ('\u{200c}', "\\x200c"),
            ('\u{200d}', "\\x200d"),
            ('\u{2060}', "\\x2060"),
            ('\u{feff}', "\\xfeff"),
        ] {
            let text = format!("a{c}b");
            let shown: String = glyphs(&text, false).iter().map(|g| g.ch).collect();
            assert_eq!(shown, format!("a{escape}b"), "{c:?}");
            assert!(glyphs(&text, false).iter().all(|g| g.marks == ['\0'; 2]));
            assert_eq!(columns(&text, false), 2 + escape.len(), "{c:?}");
            // At the start, with no character before it, too.
            let shown: String = glyphs(&format!("{c}x"), true)
                .iter()
                .map(|g| g.ch)
                .collect();
            assert_eq!(shown, format!("{escape}x"), "{c:?}");
        }
        // A backslash shows doubled: a name holding `\x1b` is not ESC's.
        let shown: String = glyphs("a\\x1b\u{1b}", false).iter().map(|g| g.ch).collect();
        assert_eq!(shown, "a\\\\x1b\\x1b");
        assert_eq!(columns("\\", true), 2);
        // A combining accent still rides on its letter.
        assert_eq!(columns("e\u{301}", false), 1);
    }

    /// `text` as a terminal is given it: each glyph's characters in turn.
    fn printed(text: &str) -> String {
        glyphs(text, false).iter().map(|g| g.text()).collect()
    }

    #[test]
    fn p5_map_01_an_emoji_sequence_is_drawn_as_wide_as_it_is_counted() {
        for (name, shown, wide) in [
            // VS16 on a text-style character: the selector goes.
            (
                "\u{2764}\u{fe0f} love letters.txt",
                "\u{2764} love letters.txt",
                18,
            ),
            ("\u{2600}\u{fe0f} summer.jpg", "\u{2600} summer.jpg", 12),
            ("1\u{fe0f}\u{20e3}", "1\u{20e3}", 1),
            // VS15 on an emoji, VS2 on a quote: the selector goes.
            ("\u{231a}\u{fe0e}", "\u{231a}", 2),
            ("\u{201c}\u{fe01}x", "\u{201c}x", 2),
            // A selector that changes nothing stays.
            ("\u{1f3b5}\u{fe0f}", "\u{1f3b5}\u{fe0f}", 2),
            ("\u{2764}\u{fe0e}", "\u{2764}\u{fe0e}", 1),
            // A skin tone on the emoji it tones goes; alone it stays.
            ("\u{1f44d}\u{1f3fd}", "\u{1f44d}", 2),
            ("a\u{1f3fd}", "a\u{1f3fd}", 3),
            // A ZWJ sequence is its emoji and the joiners' escapes.
            (
                "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
                "\u{1f468}\\x200d\u{1f469}\\x200d\u{1f467}",
                18,
            ),
            (
                "\u{1f3f3}\u{fe0f}\u{200d}\u{1f308}",
                "\u{1f3f3}\\x200d\u{1f308}",
                9,
            ),
        ] {
            assert_eq!(printed(name), shown, "{name:?}");
            assert_eq!(columns(name, false), wide, "{name:?}");
            // As wide to a terminal that measures the sequence (ratatui,
            // unicode-width's string width) as to one that measures each
            // character.
            assert_eq!(printed(name).width(), wide, "{name:?}");
            for glyph in glyphs(name, false) {
                assert_eq!(glyph.text().width(), glyph.columns(), "{name:?}");
            }
        }
    }

    #[test]
    fn p5_map_01_a_cut_falls_between_glyphs() {
        fn cut(text: &str) -> Vec<&str> {
            pieces(text, false)
                .into_iter()
                .map(|(range, _)| &text[range])
                .collect()
        }
        assert_eq!(cut("e\u{301}x"), ["e\u{301}", "x"]);
        assert_eq!(cut("\u{301}ab"), ["\u{301}a", "b"]);
        assert_eq!(cut("\u{1f44d}\u{1f3fd}!"), ["\u{1f44d}\u{1f3fd}", "!"]);
        assert_eq!(cut("a\u{1b}b"), ["a", "\u{1b}", "b"]);
        let widths: Vec<usize> = pieces("a\u{1b}\u{5199}", false)
            .into_iter()
            .map(|(_, w)| w)
            .collect();
        assert_eq!(widths, [1, 4, 2]);
        assert!(pieces("", false).is_empty());
    }

    /// Characters whose widths the rule above is about, beside plain ones.
    /// Left out: the script ligatures unicode-width counts narrower than
    /// their characters (Arabic lam-alef, Khmer coeng, Lisu tones,
    /// Tifinagh), which terminals draw either way.
    const ALPHABET: &[char] = &[
        'a',
        ' ',
        '1',
        '\u{5199}',
        '\u{301}',
        '\u{fe0f}',
        '\u{fe0e}',
        '\u{fe01}',
        '\u{20e3}',
        '\u{2764}',
        '\u{2600}',
        '\u{231a}',
        '\u{1f44d}',
        '\u{1f3b5}',
        '\u{1f468}',
        '\u{1f3fb}',
        '\u{1f3fd}',
        '\u{200d}',
        '\u{201c}',
        '\u{1f1eb}',
        '\u{1f1f7}',
        '\u{1100}',
        '\u{1161}',
        '\u{11a8}',
        '\u{1f3f4}',
        '\u{e0067}',
        '\u{1b}',
        '\\',
    ];

    proptest! {
        #[test]
        fn p5_map_01_every_row_is_as_wide_as_it_is_counted(
            picks in prop::collection::vec(0..ALPHABET.len(), 0..24)
        ) {
            let text: String = picks.iter().map(|&i| ALPHABET[i]).collect();
            prop_assert_eq!(printed(&text).width(), columns(&text, false), "{:?}", text);
            for glyph in glyphs(&text, false) {
                prop_assert_eq!(glyph.text().width(), glyph.columns(), "{:?}", text);
            }
            // The pieces cover the text and add up to its columns.
            let parts = pieces(&text, false);
            let joined: String = parts.iter().map(|(range, _)| &text[range.clone()]).collect();
            if !parts.is_empty() {
                prop_assert_eq!(joined, text.clone());
            }
            prop_assert_eq!(parts.iter().map(|(_, w)| w).sum::<usize>(), columns(&text, false));
        }
    }
}
