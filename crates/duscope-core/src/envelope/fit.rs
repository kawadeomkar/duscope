//! How long a value is as compact JSON, counted the way its reader counts,
//! and cutting its strings until it is shorter: what makes a spilled
//! envelope's preview fit `--max-chars`, and an MCP tool's result fit the
//! size it declares. What is counted is the JSON duscope writes
//! ([`json`]).

use std::io;

use serde::Serialize;
use serde_json::Value;

use super::json;

/// How characters are counted: as Unicode scalar values, which
/// `--max-chars` counts on the command line, or as UTF-16 code units, which
/// an MCP client counts a result's length in, a character past U+FFFF
/// counting twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    /// Unicode scalar values.
    Chars,
    /// UTF-16 code units.
    Utf16,
}

impl Count {
    /// The characters of `bytes`, UTF-8 that may begin or end within a
    /// character: each is counted at its first byte, so the counts of the
    /// pieces of a text add up to the text's.
    #[must_use]
    pub fn bytes(self, bytes: &[u8]) -> usize {
        let astral = self == Count::Utf16;
        bytes
            .iter()
            .map(|&b| usize::from(b & 0xC0 != 0x80) + usize::from(astral && b >= 0xF0))
            .sum()
    }

    /// The characters of `value` written as compact JSON, counted as it is
    /// written, without holding it.
    #[must_use]
    pub fn json(self, value: &impl Serialize) -> usize {
        let mut counted = Counted {
            count: self,
            chars: 0,
        };
        // The count takes every byte, so only a value serde cannot write
        // fails, and the envelope has none.
        let _ = json::to_writer(&mut counted, value);
        counted.chars
    }

    /// The characters `c` takes inside a JSON string: two for a quote, a
    /// backslash and the control characters JSON names (`\n`), six for
    /// another control character (`\u0001`), DEL and C1 among them
    /// (`\u007f`, `\u009b`).
    fn escaped(self, c: char) -> usize {
        match c {
            '"' | '\\' | '\u{8}' | '\t' | '\n' | '\u{c}' | '\r' => 2,
            c if c < ' ' || ('\u{7f}'..='\u{9f}').contains(&c) => 6,
            c if self == Count::Utf16 => c.len_utf16(),
            _ => 1,
        }
    }
}

/// A writer that counts what it is given, as [`Count`] does.
struct Counted {
    count: Count,
    chars: usize,
}

impl io::Write for Counted {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.chars += self.count.bytes(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Cuts the strings of `value`, the longest first, from their ends, until
/// its JSON is at least `excess` characters shorter; whether it now is,
/// which it is not when every string emptied is not enough. A string under
/// a `$bytes` key, or a key ending in `_raw`, that is base64, every
/// character of it one of base64's, keeps a multiple of four characters, so
/// what is left of it still decodes, to the first bytes. Any other string,
/// whatever its key (a column of `query --sql` can be named `x_raw` and
/// hold any text), is cut by characters, never within one.
pub fn cut(value: &mut Value, excess: usize, count: Count) -> bool {
    let mut left = excess;
    while left > 0 {
        // The longest string, by the characters it is written in.
        let mut longest = (0, 0);
        let mut at = 0;
        strings(value, false, &mut |text, _| {
            let length = written(text, count);
            if length > longest.1 {
                longest = (at, length);
            }
            at += 1;
        });
        let (which, length) = longest;
        if length == 0 {
            return false;
        }
        let keep = length.saturating_sub(left);
        let mut at = 0;
        let mut kept = 0;
        strings(value, false, &mut |text, base64| {
            if at == which {
                kept = shorten(text, keep, base64, count);
            }
            at += 1;
        });
        left = left.saturating_sub(length - kept);
    }
    true
}

/// Calls `f` with every string of `value`, in order, and whether it is
/// base64: under a key that marks base64 (`base64` for `value` itself), and
/// written in base64's characters alone, which are ASCII.
fn strings(value: &mut Value, base64: bool, f: &mut dyn FnMut(&mut String, bool)) {
    match value {
        Value::String(text) => {
            let base64 = base64
                && text
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='));
            f(text, base64);
        }
        Value::Array(items) => {
            for item in items {
                strings(item, false, f);
            }
        }
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                strings(item, key == "$bytes" || key.ends_with("_raw"), f);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// The characters `text` takes inside a JSON string.
#[must_use]
pub fn written(text: &str, count: Count) -> usize {
    text.chars().map(|c| count.escaped(c)).sum()
}

/// Cuts `text` to its longest start that takes at most `keep` characters
/// inside a JSON string (a multiple of four for base64, which [`strings`]
/// found to be ASCII), and returns what it takes now.
fn shorten(text: &mut String, keep: usize, base64: bool, count: Count) -> usize {
    if base64 {
        // base64 is ASCII, none of it escaped: a character is a byte.
        let end = (keep.min(text.len()) / 4) * 4;
        text.truncate(end);
        return end;
    }
    let mut taken = 0;
    let mut end = 0;
    for (at, c) in text.char_indices() {
        let width = count.escaped(c);
        if taken + width > keep {
            break;
        }
        taken += width;
        end = at + c.len_utf8();
    }
    text.truncate(end);
    taken
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Count, cut, written};

    fn chars(value: &Value, count: Count) -> usize {
        let text = serde_json::to_string(value).unwrap();
        match count {
            Count::Chars => text.chars().count(),
            Count::Utf16 => text.encode_utf16().count(),
        }
    }

    /// A value's count is its JSON's, characters or UTF-16 units, for
    /// escapes, quotes and characters past U+FFFF alike; and so is a
    /// string's inside its quotes.
    #[test]
    fn p5_mcp_02_a_count_is_the_json_as_written() {
        let value = json!({
            "a": "\u{1}\"\\\n\u{1f600}é",
            "b": [1, 2.5, null, true],
            "$bytes": "AAEC",
        });
        for count in [Count::Chars, Count::Utf16] {
            assert_eq!(count.json(&value), chars(&value, count));
            let text = "\u{1}\"\\\n\u{1f600}é";
            assert_eq!(
                written(text, count) + 2,
                chars(&Value::String(text.to_owned()), count)
            );
        }
        // Split anywhere, the bytes count as the whole does.
        let text = serde_json::to_string(&value).unwrap();
        for at in 0..text.len() {
            let (a, b) = text.as_bytes().split_at(at);
            assert_eq!(
                Count::Utf16.bytes(a) + Count::Utf16.bytes(b),
                text.encode_utf16().count()
            );
        }
    }

    /// The longest string goes first, from its end, until the value is as
    /// much shorter as asked; base64 keeps whole groups of four; a value
    /// with too little to cut says so.
    #[test]
    fn p5_mcp_02_cut_takes_the_longest_string_first() {
        let mut value = json!({"path": "x".repeat(100), "name": "short", "n": 7});
        let before = chars(&value, Count::Chars);
        assert!(cut(&mut value, 30, Count::Chars));
        assert_eq!(chars(&value, Count::Chars), before - 30);
        assert_eq!(value["path"], "x".repeat(70));
        assert_eq!(value["name"], "short");
        // Escapes count as they are written: a control character is six.
        let mut value = json!(["\u{1}".repeat(10)]);
        assert!(cut(&mut value, 7, Count::Chars));
        assert_eq!(value[0], "\u{1}".repeat(8));
        // base64, under `$bytes` or a `_raw` key, keeps a multiple of four.
        let mut value = json!([{"$bytes": "QUJD".repeat(10)}, {"name_raw": "QUJD".repeat(3)}]);
        assert!(cut(&mut value, 6, Count::Chars));
        assert_eq!(value[0]["$bytes"], "QUJD".repeat(8));
        assert_eq!(value[1]["name_raw"], "QUJD".repeat(3));
        // Every string emptied and still too long.
        let mut value = json!({"a": "xy", "n": 123_456});
        assert!(!cut(&mut value, 10, Count::Chars));
        assert_eq!(value, json!({"a": "", "n": 123_456}));
    }

    /// A string under `$bytes` or a `_raw` key that is not base64, as a
    /// column of `query --sql` named `x_raw` can hold, is cut by characters,
    /// never within one, by as much as asked; a string of base64's
    /// characters there still keeps a multiple of four.
    #[test]
    fn p5_mcp_04_a_cut_never_splits_a_character_under_a_base64_key() {
        let texts = [
            "日本".repeat(10),
            "é".repeat(15),
            "a日€\u{1f600}".repeat(6),
            "QUJ\n".repeat(5),
        ];
        for count in [Count::Chars, Count::Utf16] {
            for text in &texts {
                for key in ["$bytes", "name_raw", "x_raw"] {
                    let value = json!({ key: text, "n": 1 });
                    let before = chars(&value, count);
                    for excess in 1..=written(text, count) {
                        let mut cut_value = value.clone();
                        assert!(cut(&mut cut_value, excess, count), "{key}: {text}");
                        let left = cut_value[key].as_str().unwrap();
                        assert!(text.starts_with(left), "{key}: {left}");
                        let after = chars(&cut_value, count);
                        assert!(after <= before - excess, "{key} {excess}: {after}");
                        // At most one character's escape or surrogate pair
                        // more than asked.
                        assert!(after + 5 >= before - excess, "{key} {excess}: {after}");
                    }
                }
            }
        }
        let mut value = json!({"name_raw": "QUJD".repeat(3), "x_raw": "日".repeat(13)});
        assert!(cut(&mut value, 2, Count::Chars));
        assert_eq!(value["name_raw"], "QUJD".repeat(3));
        assert_eq!(value["x_raw"], "日".repeat(11));
        let mut value = json!({"name_raw": "QUJD".repeat(3)});
        assert!(cut(&mut value, 2, Count::Chars));
        assert_eq!(value["name_raw"], "QUJD".repeat(2));
    }

    /// DEL and C1 count as the six characters duscope writes them in
    /// (`\u009b`), and a cut takes them by six: the value comes out as much
    /// shorter as asked, at most an escape's five characters more.
    #[test]
    fn p5_core_29_a_cut_takes_del_and_c1_as_written() {
        let written_as = |value: &Value, count: Count| {
            let text = crate::envelope::json::to_string(value).unwrap();
            match count {
                Count::Chars => text.chars().count(),
                Count::Utf16 => text.encode_utf16().count(),
            }
        };
        for count in [Count::Chars, Count::Utf16] {
            assert_eq!(written("\u{7f}\u{80}\u{9b}\u{9f}", count), 24);
            assert_eq!(written("~\u{a0}", count), 2);
            let mut value = json!(["\u{9b}".repeat(10)]);
            assert_eq!(count.json(&value), 64);
            assert!(cut(&mut value, 7, count));
            assert_eq!(value[0], "\u{9b}".repeat(8));
            let mut value = json!({"path": "a\u{7f}\u{85}b".repeat(20), "n": 1});
            let before = written_as(&value, count);
            assert_eq!(count.json(&value), before);
            for excess in [1, 5, 6, 7, 13, 100] {
                let mut cut_value = value.clone();
                assert!(cut(&mut cut_value, excess, count));
                let after = written_as(&cut_value, count);
                assert_eq!(count.json(&cut_value), after);
                assert!(after <= before - excess, "{excess}: {after}");
                assert!(after + 5 >= before - excess, "{excess}: {after}");
            }
            assert!(cut(&mut value, before - 20, count));
            assert!(written_as(&value, count) <= 20);
        }
    }
}
