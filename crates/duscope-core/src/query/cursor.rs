//! Keyset cursors: where the next page of a list starts.
//!
//! A cursor is base64url (no padding) of the JSON
//! `{"scan": <id>, "after": [<value>, <id>], "filters": <hash>, "seen": <n>,
//! "now": <ns>}`: the scan it pages, the sort value and id of the last row
//! returned, a hash of the query (verb, path, depth, sort, size kind,
//! filters, and the instants its times resolved to), how many rows came
//! before the next page, and the instant the first page read as now. A
//! saved scan never changes, and a later page measures every relative time
//! (`--older-than 10d`, `stale`'s window) from the first page's instant,
//! not from its own: so the rows after that key are the same on every read
//! of it. A cursor whose scan or query differs from the command's is
//! refused: its key means nothing there. Only the text this module writes
//! decodes: one cursor has one text.

use serde::{Deserialize, Serialize};

use super::{Node, SizeKind, SortKey};
use crate::CoreError;

/// Where a page starts: after the row with sort value `value` and id `id`,
/// `seen` rows into the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct After {
    /// The last row's sort value: its size, file count or newest time
    /// (Unix nanoseconds), or 0 under `--sort path`.
    pub value: i64,
    /// The last row's id in the view the query read.
    pub id: u32,
    /// The rows returned before the next page.
    pub seen: u64,
}

impl After {
    /// The key of the row `node`, `seen` rows in, under `key` in `size`.
    pub fn of(node: &Node, key: SortKey, size: SizeKind, seen: u64) -> After {
        let value = match key {
            SortKey::Size => i64::try_from(node.size(size)).unwrap_or(i64::MAX),
            SortKey::Count => i64::try_from(node.file_count).unwrap_or(i64::MAX),
            SortKey::Mtime => node.max_mtime_ns,
            SortKey::Path => 0,
        };
        After {
            value,
            id: node.id,
            seen,
        }
    }
}

/// A page's cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    /// The id of the saved scan it pages.
    pub scan: String,
    /// The key the next page starts after.
    pub after: After,
    /// [`query_hash`] of the query it pages.
    pub filters: String,
}

/// The cursor's JSON. `now` is absent from a cursor an earlier duscope
/// wrote, which a verb refuses.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    scan: String,
    after: (i64, u32),
    filters: String,
    seen: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    now: Option<i64>,
}

impl Cursor {
    /// The cursor's text without the instant of its first page, as an
    /// earlier duscope wrote it: what a verb refuses, and what a check of
    /// the cursor's other fields alone takes.
    pub fn encode(&self) -> String {
        self.text(None)
    }

    /// The cursor as the envelope's `next_cursor` carries it: with `now`,
    /// the instant (Unix nanoseconds) its first page read as now, which
    /// every later page measures relative times from.
    pub fn encode_at(&self, now: i64) -> String {
        self.text(Some(now))
    }

    /// The text of the cursor and `now`.
    fn text(&self, now: Option<i64>) -> String {
        let wire = Wire {
            scan: self.scan.clone(),
            after: (self.after.value, self.after.id),
            filters: self.filters.clone(),
            seen: self.after.seen,
            now,
        };
        // A struct of strings and integers always serialises.
        let json = serde_json::to_vec(&wire).unwrap_or_default();
        base64url(&json)
    }

    /// The cursor `text` encodes, whatever instant it carries;
    /// [`CoreError::InvalidCursor`] when it is not one ([`Cursor::decode_at`]).
    pub fn decode(text: &str) -> Result<Cursor, CoreError> {
        Cursor::decode_at(text).map(|(cursor, _)| cursor)
    }

    /// The cursor `text` encodes, and the instant of its first page where
    /// it carries one.
    ///
    /// # Errors
    ///
    /// [`CoreError::InvalidCursor`] when `text` is not a cursor: not
    /// base64url of a cursor's JSON, or not the very text [`Cursor::encode`]
    /// or [`Cursor::encode_at`] writes of what it decodes to (padded, with
    /// bits set past its last byte, spaced, its fields in another order or
    /// spelled otherwise), so that one cursor has one text.
    pub fn decode_at(text: &str) -> Result<(Cursor, Option<i64>), CoreError> {
        let invalid = |why: &str| CoreError::InvalidCursor(format!("--cursor {why}"));
        let json = from_base64url(text).ok_or_else(|| invalid("is not base64url"))?;
        let wire: Wire =
            serde_json::from_slice(&json).map_err(|_| invalid("is not a duscope cursor"))?;
        let cursor = Cursor {
            scan: wire.scan,
            after: After {
                value: wire.after.0,
                id: wire.after.1,
                seen: wire.seen,
            },
            filters: wire.filters,
        };
        if cursor.text(wire.now) != text {
            return Err(invalid("is not a cursor as duscope writes it"));
        }
        Ok((cursor, wire.now))
    }
}

/// A short hash of a query's parts (FNV-1a, 64 bits, in hex), which a
/// cursor carries and the next command compares: the parts are separated,
/// so `["ab", "c"]` and `["a", "bc"]` differ.
pub fn query_hash<'a>(parts: impl IntoIterator<Item = &'a str>) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut eat = |byte: u8| {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    };
    for part in parts {
        for &byte in part.as_bytes() {
            eat(byte);
        }
        eat(0);
    }
    format!("{hash:016x}")
}

/// The base64url alphabet (RFC 4648 §5).
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// `bytes` in base64url, without padding.
pub(crate) fn base64url(bytes: &[u8]) -> String {
    crate::envelope::encode64(bytes, ALPHABET, false)
}

/// The bytes of base64url `text`, padding allowed; `None` when it is not
/// base64url.
pub(crate) fn from_base64url(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut acc: u32 = 0;
    let mut bits = 0;
    for byte in text.bytes() {
        let value = ALPHABET.iter().position(|&a| a == byte)?;
        acc = (acc << 6) | u32::try_from(value).ok()?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(u8::try_from((acc >> bits) & 0xff).ok()?);
        }
    }
    // A last character that carries only padding bits is not base64.
    (bits < 6).then_some(out)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{After, Cursor, base64url, from_base64url, query_hash};

    proptest! {
        #[test]
        fn p2_qry_02_base64url_round_trips(bytes in proptest::collection::vec(any::<u8>(), 0..64)) {
            let text = base64url(&bytes);
            prop_assert!(text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
            prop_assert_eq!(from_base64url(&text), Some(bytes));
        }

        #[test]
        fn p2_qry_02_a_cursor_round_trips(
            scan in "[0-9a-f]{12}",
            value in any::<i64>(),
            id in any::<u32>(),
            seen in any::<u64>(),
            filters in "[0-9a-f]{16}",
        ) {
            let cursor = Cursor { scan, after: After { value, id, seen }, filters };
            prop_assert_eq!(Cursor::decode(&cursor.encode()).unwrap(), cursor);
        }
    }

    proptest! {
        #[test]
        fn p5_core_23_a_cursor_carries_the_instant_of_its_first_page(
            value in any::<i64>(),
            id in any::<u32>(),
            seen in any::<u64>(),
            now in any::<i64>(),
        ) {
            let cursor = Cursor {
                scan: "0123456789ab".to_owned(),
                after: After { value, id, seen },
                filters: "0123456789abcdef".to_owned(),
            };
            let text = cursor.encode_at(now);
            prop_assert_eq!(Cursor::decode_at(&text).unwrap(), (cursor.clone(), Some(now)));
            prop_assert_eq!(Cursor::decode(&text).unwrap(), cursor.clone());
            prop_assert_eq!(Cursor::decode_at(&cursor.encode()).unwrap(), (cursor, None));
        }
    }

    #[test]
    fn p5_core_23_only_the_text_duscope_writes_decodes() {
        let cursor = Cursor {
            scan: "0123456789ab".to_owned(),
            after: After {
                value: 4096,
                id: 7,
                seen: 2,
            },
            filters: "0123456789abcdef".to_owned(),
        };
        let json = |text: &str| base64url(text.as_bytes());
        let canonical = r#"{"scan":"0123456789ab","after":[4096,7],"filters":"0123456789abcdef","seen":2,"now":5}"#;
        assert_eq!(cursor.encode_at(5), json(canonical));
        assert_eq!(
            Cursor::decode_at(&json(canonical)).unwrap(),
            (cursor.clone(), Some(5))
        );
        let text = cursor.encode_at(5);
        let bytes = from_base64url(&text).unwrap();
        // The last character's lowest bit, which no byte reads: the JSON's
        // length is not a multiple of three.
        assert_ne!(bytes.len() % 3, 0);
        let last = text.bytes().last().unwrap();
        let at = super::ALPHABET.iter().position(|&a| a == last).unwrap();
        let bits = format!(
            "{}{}",
            &text[..text.len() - 1],
            char::from(super::ALPHABET[at | 1])
        );
        assert_eq!(from_base64url(&bits), Some(bytes));
        for refused in [
            format!("{text}="),
            format!("{text}=="),
            format!(" {text}"),
            format!("{text}\n"),
            bits,
            json(&canonical.replace(':', ": ")),
            json(
                r#"{"after":[4096,7],"scan":"0123456789ab","filters":"0123456789abcdef","seen":2,"now":5}"#,
            ),
            json(
                r#"{"scan":"0123456789ab","after":[4096,7],"filters":"0123456789abcdef","seen":2,"now":null}"#,
            ),
            json(
                r#"{"scan":"0123456789ab","after":[4096,7],"filters":"0123456789abcdef","seen":2,"now":5.0}"#,
            ),
            json(
                r#"{"scan":"0123456789ab","after":[4096,7],"filters":"0123456789abcdef","seen":02,"now":5}"#,
            ),
            json(
                r#"{"scan":"\u0030123456789ab","after":[4096,7],"filters":"0123456789abcdef","seen":2,"now":5}"#,
            ),
        ] {
            assert!(Cursor::decode_at(&refused).is_err(), "{refused:?}");
            assert!(Cursor::decode(&refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn p2_qry_02_what_is_not_a_cursor_is_refused() {
        for text in ["", "!!!", "e30", "bm90IGpzb24", "eyJzY2FuIjoxfQ"] {
            assert!(Cursor::decode(text).is_err(), "{text:?}");
        }
        assert_ne!(query_hash(["ab", "c"]), query_hash(["a", "bc"]));
        assert_eq!(query_hash(["top"]).len(), 16);
    }
}
