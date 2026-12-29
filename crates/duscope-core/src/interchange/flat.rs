//! A flat row an entry, for `jq` and pandas: NDJSON (an object a line) or
//! CSV (a heading line, then a record a line, RFC 4180 quoting).
//!
//! The fields, in order: `path` (absolute), `kind`, `depth` (below the
//! exported entry), `allocated_bytes` and `apparent_bytes` (the entry's
//! own), `charged` (whether its bytes are in the totals: false for a later
//! hard link or a clone member charged elsewhere), `nlink` (null, or empty
//! in CSV, where the scan recorded none: an import whose file lists a hard
//! link without its count), `mtime` (RFC 3339), and for a directory
//! `subtree_allocated_bytes` and `subtree_apparent_bytes` (null, or empty
//! in CSV, for anything else).
//! NDJSON starts each row with `"type": "entry"`, as every line of
//! `--format ndjson` names its kind (a failure that ends the rows is a line
//! of `type` `error`), adds `path_raw` (base64) for a path that is not
//! UTF-8, as the envelope does for names, and writes JSON as the envelope
//! does (DEL and C1 as `\u` escapes, [`json`]); CSV writes such a path
//! lossily.

use std::fmt::Write as _;
use std::io::Write;

use serde::Serialize;

use super::{Paths, Row, RowKind, walk};
use crate::CoreError;
use crate::envelope::{base64, json};
use crate::index::Index;
use crate::query::timegrammar::iso8601;

/// The fields, in the order the rows write them.
pub const FIELDS: [&str; 10] = [
    "path",
    "kind",
    "depth",
    "allocated_bytes",
    "apparent_bytes",
    "charged",
    "nlink",
    "mtime",
    "subtree_allocated_bytes",
    "subtree_apparent_bytes",
];

/// NDJSON or CSV.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flat {
    /// A JSON object a line.
    Ndjson,
    /// A heading line, then a record a line.
    Csv,
}

/// A row as the flat formats write it.
#[derive(Serialize)]
struct FlatRow<'a> {
    /// The line's kind, `entry`, which NDJSON writes first.
    #[serde(rename = "type")]
    line: &'static str,
    path: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path_raw: Option<&'a str>,
    kind: &'static str,
    depth: u32,
    allocated_bytes: u64,
    apparent_bytes: u64,
    charged: bool,
    nlink: Option<u64>,
    mtime: String,
    subtree_allocated_bytes: Option<u64>,
    subtree_apparent_bytes: Option<u64>,
}

/// Writes the entries from `base` down to `out`.
///
/// # Errors
///
/// When the index cannot be read or `out` written.
pub fn write(index: &Index, base: u32, flat: Flat, out: &mut dyn Write) -> Result<(), CoreError> {
    write_with(index, base, flat, out, &mut Paths::default())
}

/// [`write()`], and the rows it wrote: every entry from `base` down.
///
/// # Errors
///
/// As [`write()`].
pub fn write_counted(
    index: &Index,
    base: u32,
    flat: Flat,
    out: &mut dyn Write,
) -> Result<u64, CoreError> {
    counted_with(index, base, flat, out, &mut Paths::default())
}

/// [`write()`], each row's path built in `paths`.
pub(crate) fn write_with(
    index: &Index,
    base: u32,
    flat: Flat,
    out: &mut dyn Write,
    paths: &mut Paths,
) -> Result<(), CoreError> {
    counted_with(index, base, flat, out, paths).map(|_| ())
}

/// [`write_counted`], each row's path built in `paths`.
///
/// What a row needs as long as its path (the path as text where it is not
/// UTF-8, its `path_raw`, a CSV record) is built in a buffer every row
/// reuses, so that the rows allocate for it as often as the longest grows,
/// not once a row: a deep tree's paths take megabytes each, and a copy of
/// each, every one larger than the last, left the allocator holding many.
fn counted_with(
    index: &Index,
    base: u32,
    flat: Flat,
    out: &mut dyn Write,
    paths: &mut Paths,
) -> Result<u64, CoreError> {
    if flat == Flat::Csv {
        writeln!(out, "{}", FIELDS.join(","))?;
    }
    let mut lossy = String::new();
    let mut base64ed = String::new();
    let mut record = String::new();
    let mut rows = 0;
    walk(index, base, |row| {
        rows += 1;
        let path = paths.path(row);
        let (path, path_raw) = if let Ok(path) = std::str::from_utf8(path) {
            (path, None)
        } else {
            lossy_into(&mut lossy, path);
            base64_into(&mut base64ed, path);
            (lossy.as_str(), Some(base64ed.as_str()))
        };
        let row = FlatRow {
            line: "entry",
            path,
            path_raw,
            kind: kind(row),
            depth: row.depth,
            allocated_bytes: row.allocated,
            apparent_bytes: row.apparent,
            charged: row.charged,
            nlink: row.nlink,
            mtime: iso8601(row.mtime_ns),
            subtree_allocated_bytes: row.dir.map(|d| d.cum_allocated),
            subtree_apparent_bytes: row.dir.map(|d| d.cum_apparent),
        };
        match flat {
            Flat::Ndjson => {
                json::to_writer(&mut *out, &row).map_err(std::io::Error::other)?;
                out.write_all(b"\n")?;
            }
            Flat::Csv => {
                let optional = |n: Option<u64>| n.map(|n| n.to_string()).unwrap_or_default();
                record.clear();
                push_csv(&mut record, row.path);
                let _ = writeln!(
                    record,
                    ",{},{},{},{},{},{},{},{},{}",
                    row.kind,
                    row.depth,
                    row.allocated_bytes,
                    row.apparent_bytes,
                    row.charged,
                    optional(row.nlink),
                    row.mtime,
                    optional(row.subtree_allocated_bytes),
                    optional(row.subtree_apparent_bytes),
                );
                out.write_all(record.as_bytes())?;
            }
        }
        Ok(())
    })?;
    Ok(rows)
}

fn kind(row: &Row) -> &'static str {
    match row.kind {
        RowKind::Dir => "dir",
        RowKind::File => "file",
        RowKind::Symlink => "symlink",
        RowKind::Other => "other",
    }
}

/// `bytes` as text in `text`, one U+FFFD for each byte that is not UTF-8
/// or character cut short, as [`String::from_utf8_lossy`] gives it.
fn lossy_into(text: &mut String, bytes: &[u8]) {
    text.clear();
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            text.push(char::REPLACEMENT_CHARACTER);
        }
    }
}

/// `bytes` in base64 in `text`, as [`base64`] gives it, encoded 3 KiB at a
/// time: a whole number of 3-byte groups, so only the last pads.
fn base64_into(text: &mut String, bytes: &[u8]) {
    text.clear();
    for chunk in bytes.chunks(3 << 10) {
        text.push_str(&base64(chunk));
    }
}

/// Appends `field` to `record` as a CSV field: quoted, with its quotes
/// doubled, when it holds a comma, a quote or a line break.
fn push_csv(record: &mut String, field: &str) {
    if !field.contains([',', '"', '\n', '\r']) {
        record.push_str(field);
        return;
    }
    record.push('"');
    for (i, part) in field.split('"').enumerate() {
        if i > 0 {
            record.push_str("\"\"");
        }
        record.push_str(part);
    }
    record.push('"');
}

/// `field` as a CSV field ([`push_csv`]).
#[cfg(test)]
fn csv(field: &str) -> String {
    let mut record = String::new();
    push_csv(&mut record, field);
    record
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::{base64_into, csv, lossy_into, push_csv};
    use crate::envelope::base64;

    proptest! {
        /// What the rows build in the buffers they reuse is what each row
        /// built for itself before: a path that is not UTF-8 as
        /// `String::from_utf8_lossy` gives it, its `path_raw` as `base64`
        /// gives it (across the 3 KiB chunks it is encoded in), and a CSV
        /// field quoted as before, each after a longer one in the same
        /// buffer.
        #[test]
        fn p5_sec_18_the_reused_buffers_hold_what_each_row_built(
            bytes in prop::collection::vec(any::<u8>(), 0..7_000),
            field in "[a-z,\"\r\n/]{0,40}",
        ) {
            let (mut text, mut raw, mut record) = (String::new(), String::new(), String::new());
            let longer: Vec<u8> = bytes.iter().chain(&bytes).chain(b"\xff\xfe").copied().collect();
            lossy_into(&mut text, &longer);
            base64_into(&mut raw, &longer);
            push_csv(&mut record, &format!("{field}{field},"));
            lossy_into(&mut text, &bytes);
            prop_assert_eq!(&text, &String::from_utf8_lossy(&bytes));
            base64_into(&mut raw, &bytes);
            prop_assert_eq!(&raw, &base64(&bytes));
            record.clear();
            push_csv(&mut record, &field);
            let before = if field.contains([',', '"', '\n', '\r']) {
                format!("\"{}\"", field.replace('"', "\"\""))
            } else {
                field.clone()
            };
            prop_assert_eq!(&record, &before);
            prop_assert_eq!(csv(&field), before);
        }
    }

    /// The same at the chunks' edges: 3 KiB, a byte either side, two
    /// chunks, and a run that is not UTF-8 across the first edge.
    #[test]
    fn p5_sec_18_base64_and_lossy_text_hold_at_the_chunks_edges() {
        let mut raw = String::new();
        let mut text = String::new();
        for len in [0usize, 1, 3071, 3072, 3073, 6144, 6145] {
            let mut bytes: Vec<u8> = (0..len).map(|i| u8::try_from(i % 251).unwrap()).collect();
            if len > 3072 {
                bytes[3071] = 0xff;
                bytes[3072] = 0xc3;
            }
            base64_into(&mut raw, &bytes);
            assert_eq!(raw, base64(&bytes), "{len} bytes");
            lossy_into(&mut text, &bytes);
            assert_eq!(text, String::from_utf8_lossy(&bytes), "{len} bytes");
        }
    }

    #[test]
    fn p2_cli_02_csv_fields_are_quoted_as_rfc_4180_says() {
        assert_eq!(csv("/a/b"), "/a/b");
        assert_eq!(csv("/a,b"), "\"/a,b\"");
        assert_eq!(csv("say \"hi\""), "\"say \"\"hi\"\"\"");
        assert_eq!(csv("line\nbreak"), "\"line\nbreak\"");
    }
}
