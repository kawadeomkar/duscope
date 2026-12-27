//! How duscope writes JSON: `serde_json`'s compact form, with DEL and the C1
//! control characters (U+007F to U+009F) written as `\u` escapes, as the C0
//! control characters already are. A string means the same to a reader, and
//! nothing duscope writes as JSON holds a character that a terminal showing
//! it acts on.
//!
//! Every writer of JSON uses [`Formatter`] or [`write_fragment`]: the
//! envelope and `ndjson` lines on the command line, `export`'s ncdu and
//! `ndjson` files, and the MCP server's messages. So does every count of
//! what they write ([`fit`](super::fit)'s characters, `query`'s 16 MiB), so
//! that a count is what is written.

use std::io;

use serde::Serialize;

/// `serde_json`'s compact formatter, with DEL and C1 written as `\u00XX`, in
/// strings and in JSON already written (a `RawValue`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Formatter;

impl serde_json::ser::Formatter for Formatter {
    /// A run of a string's characters that JSON's own escapes leave as they
    /// are: `serde_json` splits a string only at the characters it escapes,
    /// all ASCII, so a C1 character's two bytes arrive together.
    fn write_string_fragment<W>(&mut self, writer: &mut W, fragment: &str) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        write_fragment(writer, fragment.as_bytes())
    }

    /// JSON already written: valid JSON holds DEL or C1 only inside a
    /// string, never after a backslash, where its escape means the same.
    fn write_raw_fragment<W>(&mut self, writer: &mut W, fragment: &str) -> io::Result<()>
    where
        W: ?Sized + io::Write,
    {
        write_fragment(writer, fragment.as_bytes())
    }
}

/// Writes `bytes`, the text of a JSON string that needs none of JSON's own
/// escapes, with DEL (the byte 0x7F) and each C1 control character (the
/// bytes 0xC2 0x80 to 0xC2 0x9F) as `\u00XX`, and every other byte as it
/// is. `bytes` need not be UTF-8 (ncdu's names are written as the
/// filesystem gave them): 0xC2 only ever starts a character, so a reader
/// that decodes those two bytes reads the same character as the escape.
pub fn write_fragment<W>(writer: &mut W, bytes: &[u8]) -> io::Result<()>
where
    W: ?Sized + io::Write,
{
    let mut start = 0;
    let mut at = 0;
    while let Some(found) = candidate(&bytes[at..]) {
        at += found;
        let (code, width) = match (bytes[at], bytes.get(at + 1)) {
            (0x7f, _) => (0x7f, 1),
            (0xc2, Some(&next @ 0x80..=0x9f)) => (next, 2),
            _ => {
                at += 1;
                continue;
            }
        };
        writer.write_all(&bytes[start..at])?;
        writer.write_all(&escape(code))?;
        at += width;
        start = at;
    }
    writer.write_all(&bytes[start..])
}

/// Where the first 0x7F or 0xC2 in `bytes` is, the bytes DEL and a C1
/// character start with. It reads eight bytes at a time: every string
/// duscope writes as JSON passes here, and almost none holds either.
fn candidate(bytes: &[u8]) -> Option<usize> {
    const ONES: u64 = u64::from_ne_bytes([0x01; 8]);
    const HIGHS: u64 = u64::from_ne_bytes([0x80; 8]);
    const DEL: u64 = u64::from_ne_bytes([0x7f; 8]);
    const LEAD: u64 = u64::from_ne_bytes([0xc2; 8]);
    // Whether a byte of `word` is zero (exact as to whether, though not as
    // to which: a borrow from a zero byte can mark the one above it too).
    let zero = |word: u64| word.wrapping_sub(ONES) & !word & HIGHS != 0;
    let (words, _) = bytes.as_chunks::<8>();
    let mut skipped = 0;
    for word in words {
        let word = u64::from_ne_bytes(*word);
        if zero(word ^ DEL) || zero(word ^ LEAD) {
            break;
        }
        skipped += 8;
    }
    bytes[skipped..]
        .iter()
        .position(|&b| b == 0x7f || b == 0xc2)
        .map(|at| skipped + at)
}

/// `\u00XX` for the code point `code`, its hex digits lowercase as
/// `serde_json` writes its own.
fn escape(code: u8) -> [u8; 6] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    [
        b'\\',
        b'u',
        b'0',
        b'0',
        HEX[usize::from(code >> 4)],
        HEX[usize::from(code & 0xf)],
    ]
}

/// Writes `value` as compact JSON to `writer`, through [`Formatter`].
///
/// # Errors
///
/// What `writer` fails with, or a value serde cannot write (a map whose
/// keys are not strings).
pub fn to_writer<W, T>(writer: W, value: &T) -> serde_json::Result<()>
where
    W: io::Write,
    T: ?Sized + Serialize,
{
    value.serialize(&mut serde_json::Serializer::with_formatter(
        writer, Formatter,
    ))
}

/// `value` as compact JSON, through [`Formatter`].
///
/// # Errors
///
/// A value serde cannot write.
pub fn to_vec<T>(value: &T) -> serde_json::Result<Vec<u8>>
where
    T: ?Sized + Serialize,
{
    let mut out = Vec::with_capacity(128);
    to_writer(&mut out, value)?;
    Ok(out)
}

/// `value` as compact JSON text, through [`Formatter`].
///
/// # Errors
///
/// A value serde cannot write.
pub fn to_string<T>(value: &T) -> serde_json::Result<String>
where
    T: ?Sized + Serialize,
{
    // The escapes replace whole characters with ASCII: the text stays UTF-8.
    String::from_utf8(to_vec(value)?).map_err(serde::ser::Error::custom)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use proptest::prelude::*;
    use serde_json::value::RawValue;
    use serde_json::{Value, json};

    use super::{to_string, to_vec, write_fragment};
    use crate::envelope::fit::{self, Count};

    /// Whether `bytes` hold DEL or a C1 character as it is.
    fn raw(bytes: &[u8]) -> bool {
        bytes.contains(&0x7f)
            || bytes
                .windows(2)
                .any(|w| w[0] == 0xc2 && (0x80..=0x9f).contains(&w[1]))
    }

    /// DEL and C1, at either end of a string, beside the characters JSON
    /// escapes itself (so at the ends of `serde_json`'s fragments), in a key
    /// and in a value, are `\u00XX`; the characters around them, U+007E,
    /// U+00A0 (`C2 A0`), `é` and U+0100 (`C4 80`), stay as they are.
    #[test]
    fn p5_core_29_del_and_c1_are_written_as_u_escapes() {
        let value = json!({
            "k\u{9b}\u{7f}": "\u{7f}a\u{80}\"\u{9b}\n\u{9f}\u{1}\u{7f}\\\u{85}",
            "n": "~\u{a0}é\u{100}\u{1f600}",
        });
        assert_eq!(
            to_string(&value).unwrap(),
            "{\"k\\u009b\\u007f\":\"\\u007fa\\u0080\\\"\\u009b\\n\\u009f\\u0001\\u007f\\\\\\u0085\",\
             \"n\":\"~\u{a0}é\u{100}\u{1f600}\"}"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&to_vec(&value).unwrap()).unwrap(),
            value
        );
        // Every one of the 33, alone.
        for code in 0x7f..=0x9f_u32 {
            let c = char::from_u32(code).unwrap();
            assert_eq!(
                to_string(&c.to_string()).unwrap(),
                format!("\"\\u{code:04x}\"")
            );
        }
        // Their neighbours, alone.
        for c in ['\u{7e}', '\u{a0}', '\u{ff}'] {
            assert_eq!(to_string(&c.to_string()).unwrap(), format!("\"{c}\""));
        }
    }

    /// JSON already written, a `RawValue` that `serde_json` wrote with DEL
    /// and C1 as they are, is written with its strings escaped the same,
    /// and reads back as the same value.
    #[test]
    fn p5_core_29_json_already_written_is_escaped_the_same() {
        let value = json!({"a\u{7f}": ["\u{9b}2J", {"b": "x\u{80}\"\u{9f}"}]});
        let already: Box<RawValue> = serde_json::value::to_raw_value(&value).unwrap();
        assert!(raw(already.get().as_bytes()));
        // In a map, as the MCP server's result holds a tool's envelope.
        let written = to_vec(&BTreeMap::from([("r", &*already)])).unwrap();
        assert!(!raw(&written), "{}", String::from_utf8_lossy(&written));
        let back: Value = serde_json::from_slice(&written).unwrap();
        assert_eq!(back["r"], value);
        assert_eq!(
            to_string(&*already).unwrap(),
            to_string(&value).unwrap(),
            "a raw value is written as the value is"
        );
    }

    /// Bytes that are not UTF-8: a C1 pair is escaped wherever it stands,
    /// after a byte that starts no character too; `C2` alone, or before a
    /// byte past `9F`, is not.
    #[test]
    fn p5_core_29_a_fragment_that_is_not_utf8_has_its_c1_escaped() {
        let mut out = Vec::new();
        write_fragment(
            &mut out,
            b"\xff\xc2\x9b\xe0\xc2\x80\xc2\xa0\xc2\xc2\x9f\x7f\xc2",
        )
        .unwrap();
        assert_eq!(
            out,
            b"\xff\\u009b\xe0\\u0080\xc2\xa0\xc2\\u009f\\u007f\xc2".to_vec()
        );
    }

    /// The characters the strategies draw from: ASCII, the C0, DEL, C1 and
    /// the characters about them, what JSON escapes, two- to four-byte
    /// UTF-8.
    fn text() -> impl Strategy<Value = String> {
        let chars = prop_oneof![
            4 => (0x20_u32..0x7f).prop_map(|c| char::from_u32(c).unwrap()),
            3 => (0x7e_u32..=0xa1).prop_map(|c| char::from_u32(c).unwrap()),
            2 => (0_u32..0x20).prop_map(|c| char::from_u32(c).unwrap()),
            2 => prop::sample::select(vec!['"', '\\', 'é', '\u{100}', '\u{202e}', '\u{1f600}']),
            1 => any::<char>(),
        ];
        prop::collection::vec(chars, 0..40).prop_map(|cs| cs.into_iter().collect())
    }

    /// A value of such strings, as keys and values, nested.
    fn value() -> impl Strategy<Value = Value> {
        let leaf = prop_oneof![
            text().prop_map(Value::String),
            any::<i64>().prop_map(Value::from),
            Just(Value::Null),
        ];
        leaf.prop_recursive(3, 24, 4, |inner| {
            prop_oneof![
                prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
                prop::collection::btree_map(text(), inner, 0..4)
                    .prop_map(|map| Value::Object(map.into_iter().collect())),
            ]
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// For any value: what is written holds no DEL or C1 as it is and
        /// reads back as the value; and each count is what is written:
        /// [`Count::json`] in characters and UTF-16 units, [`fit::written`]
        /// inside a string's quotes, and `query`'s count in bytes.
        #[test]
        fn p5_core_29_every_count_is_what_is_written(value in value(), text in text()) {
            let written = to_string(&value).unwrap();
            prop_assert!(!raw(written.as_bytes()), "{}", written);
            prop_assert_eq!(&serde_json::from_str::<Value>(&written).unwrap(), &value);
            prop_assert_eq!(Count::Chars.json(&value), written.chars().count());
            prop_assert_eq!(Count::Utf16.json(&value), written.encode_utf16().count());
            prop_assert_eq!(crate::query::sql::written(&value), written.len());

            let string = to_string(&text).unwrap();
            prop_assert!(!raw(string.as_bytes()), "{}", string);
            prop_assert_eq!(serde_json::from_str::<String>(&string).unwrap(), text.clone());
            prop_assert_eq!(fit::written(&text, Count::Chars) + 2, string.chars().count());
            prop_assert_eq!(fit::written(&text, Count::Utf16) + 2, string.encode_utf16().count());
            prop_assert_eq!(crate::query::sql::written(&text), string.len());
        }

        /// For any bytes, mostly DEL, 0xC2 and the bytes that may follow it,
        /// at every offset in and across the eight-byte words the scan reads:
        /// [`write_fragment`] writes what a pass over each byte in turn does.
        #[test]
        fn p5_core_29_the_scan_finds_del_and_c1_at_any_offset(bytes in prop::collection::vec(
            prop_oneof![
                3 => prop::sample::select(vec![0x7f_u8, 0xc2, 0x80, 0x9b, 0x9f, 0xa0, 0x7e, 0xc3]),
                2 => any::<u8>(),
                3 => Just(b'a'),
            ],
            0..80,
        )) {
            let mut written = Vec::new();
            write_fragment(&mut written, &bytes).unwrap();
            let mut expected = Vec::new();
            let mut at = 0;
            while at < bytes.len() {
                match (bytes[at], bytes.get(at + 1)) {
                    (0x7f, _) => expected.extend_from_slice(b"\\u007f"),
                    (0xc2, Some(&next @ 0x80..=0x9f)) => {
                        expected.extend_from_slice(format!("\\u{next:04x}").as_bytes());
                        at += 1;
                    }
                    (byte, _) => expected.push(byte),
                }
                at += 1;
            }
            prop_assert_eq!(written, expected);
        }
    }
}
