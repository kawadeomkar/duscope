//! ncdu's JSON export format, major 1, minor 2 (dev.yorhel.nl/ncdu/jsonfmt):
//! `[1, 2, {metadata}, [{root's info}, child, …]]`, a directory an array
//! whose first element is its info object and a file an info object.
//!
//! - **Sizes** are each entry's own (`asize` apparent, `dsize` on disk), a
//!   directory's too, as ncdu writes them; ncdu adds them up on import.
//! - **A hard-linked file** carries `ino`, `hlnkc` and `nlink`, and its full
//!   sizes at every link: ncdu counts each inode once; `nlink` is left out
//!   where the scan recorded none (an import of a file that gave none, as
//!   ncdu 1's does). A file with links
//!   the scan did not group (on an overlay volume, whose inode numbers do
//!   not identify a file) has none of the three, so ncdu counts each link,
//!   as duscope does.
//! - **A clone member the scan charged elsewhere** (its blocks counted at
//!   another member of its group) has `dsize` 0, and so has every link of
//!   its inode; its `asize` is whole. ncdu, which knows no clones, then
//!   totals the bytes on disk as the scan does.
//! - **Names** are written as the filesystem gave them, as ncdu writes
//!   them: quotes, backslashes and control characters (C0, DEL and C1)
//!   escaped, other bytes as they are, so a name that is not UTF-8 survives
//!   the round trip (strict JSON readers need UTF-8 names).
//! - **A directory the scan did not enter** is an info object with
//!   `excluded`: `pattern` (an exclude pattern, or a cache rule:
//!   ncdu has no name for one), `otherfs` (an automount point it did not
//!   mount too), `kernfs`, or `frmlnk` for the volume a macOS scan reaches
//!   through its firmlinks; one it could not read has `read_error`.
//! - **`dev`** is on the root and on each directory whose device differs
//!   from its parent's; `mtime` (whole seconds) on every entry but in the
//!   export of an import whose file held no times
//!   ([`Index::times_absent`]), and `uid`, `gid` and `mode` where the scan
//!   collected them. Where it did not, `mode` holds only the type bits of a
//!   symbolic link and of a directory written as an info object (one the
//!   scan did not enter), which the format gives no other way to tell:
//!   `notreg` says only that an entry is not a regular file, and an info
//!   object is a directory only where `mode` says so. Any other entry that
//!   is not a regular file is `notreg` alone.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::Write;

use super::{Row, RowKind, seconds, walk};
use crate::CoreError;
use crate::envelope::json;
use crate::index::Index;

/// What the metadata object says.
#[derive(Debug, Clone)]
pub struct NcduOpts {
    /// The writing program's version.
    pub progver: &'static str,
    /// When the tree was read, Unix seconds: the scan's start, as ncdu
    /// records its own scan's.
    pub timestamp: i64,
}

/// Writes the entries from `base` down to `out`.
///
/// # Errors
///
/// When the index cannot be read or `out` written.
pub fn write(
    index: &Index,
    base: u32,
    opts: &NcduOpts,
    out: &mut dyn Write,
) -> Result<(), CoreError> {
    write_counted(index, base, opts, out).map(|_| ())
}

/// [`write()`], and the rows it wrote: every entry from `base` down.
///
/// # Errors
///
/// As [`write()`].
pub fn write_counted(
    index: &Index,
    base: u32,
    opts: &NcduOpts,
    out: &mut dyn Write,
) -> Result<u64, CoreError> {
    writeln!(
        out,
        "[1,2,{{\"progname\":\"duscope\",\"progver\":\"{}\",\"timestamp\":{}}},",
        opts.progver, opts.timestamp
    )?;
    let times = !index.times_absent();
    // The open directories: their last id and device.
    let mut open: Vec<(u32, u64)> = Vec::new();
    // The inodes of clone members charged elsewhere that have later links.
    let mut cloned: HashSet<(u64, u64)> = HashSet::new();
    let mut first = true;
    let mut rows = 0;
    walk(index, base, |row| {
        rows += 1;
        while open.last().is_some_and(|&(last, _)| last < row.id) {
            out.write_all(b"]")?;
            open.pop();
        }
        if !first {
            out.write_all(b",\n")?;
        }
        first = false;
        let parent_dev = open.last().map(|&(_, dev)| dev);
        // An excluded directory has nothing under it in the index; one
        // that had would still open its array.
        let array = row
            .dir
            .filter(|dir| row.excluded.is_none() || dir.last_id > row.id);
        // A clone member charged elsewhere; the first link of an inode
        // comes first, in pre-order.
        let elsewhere = row.dir.is_none()
            && !row.charged
            && (!row.later_link || row.inode.is_some_and(|inode| cloned.contains(&inode)));
        if elsewhere
            && !row.later_link
            && let Some(inode) = row.inode
        {
            cloned.insert(inode);
        }
        let info = info(row, parent_dev, times, elsewhere, array.is_some());
        match array {
            Some(dir) => {
                out.write_all(b"[")?;
                out.write_all(&info)?;
                open.push((dir.last_id, dir.dev));
            }
            None => out.write_all(&info)?,
        }
        Ok(())
    })?;
    for _ in &open {
        out.write_all(b"]")?;
    }
    out.write_all(b"]\n")?;
    Ok(rows)
}

/// A row's info object; `parent_dev` is the open directory's device;
/// `times` whether the scan holds modification times; `elsewhere` whether
/// its bytes on disk are charged to another clone member; `array` whether
/// it opens a directory's array.
fn info(row: &Row, parent_dev: Option<u64>, times: bool, elsewhere: bool, array: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(96);
    out.extend_from_slice(b"{\"name\":");
    string(&mut out, &row.name);
    let mut fields = String::new();
    let dsize = if elsewhere { 0 } else { row.allocated };
    let _ = write!(fields, ",\"asize\":{},\"dsize\":{dsize}", row.apparent);
    if let Some(dir) = row.dir
        && parent_dev != Some(dir.dev)
    {
        let _ = write!(fields, ",\"dev\":{}", dir.dev);
    }
    if row.nlink.is_none_or(|n| n > 1)
        && let Some((_, ino)) = row.inode
    {
        let _ = write!(fields, ",\"ino\":{ino},\"hlnkc\":true");
        if let Some(nlink) = row.nlink {
            let _ = write!(fields, ",\"nlink\":{nlink}");
        }
    }
    if matches!(row.kind, RowKind::Symlink | RowKind::Other) {
        fields.push_str(",\"notreg\":true");
    }
    if row.dir.is_some_and(|d| d.unreadable) {
        fields.push_str(",\"read_error\":true");
    }
    if let Some(why) = row.excluded {
        let _ = write!(fields, ",\"excluded\":\"{why}\"");
    }
    if let (Some(uid), Some(gid), Some(mode)) = (row.uid, row.gid, row.mode) {
        let _ = write!(
            fields,
            ",\"uid\":{uid},\"gid\":{gid},\"mode\":{}",
            mode & 0xffff
        );
    } else if let Some(bits) = type_bits(row.kind, array) {
        let _ = write!(fields, ",\"mode\":{bits}");
    }
    let mtime = seconds(row.mtime_ns);
    if times && mtime >= 0 {
        let _ = write!(fields, ",\"mtime\":{mtime}");
    }
    out.extend_from_slice(fields.as_bytes());
    out.push(b'}');
    out
}

/// The type bits of `st_mode` the export writes for an entry of `kind`
/// where the scan collected no mode: a symbolic link's, and a directory's
/// written as an info object (not `array`).
fn type_bits(kind: RowKind, array: bool) -> Option<u32> {
    match kind {
        RowKind::Symlink => Some(0o120_000),
        RowKind::Dir if !array => Some(0o040_000),
        _ => None,
    }
}

/// `bytes` as a JSON string, as ncdu writes one: `"` and `\` escaped, C0
/// control characters as `\u00XX` (`\n` and `\t` as those), DEL and C1 as
/// duscope's JSON writes them ([`json::write_fragment`]), every other byte
/// as it is.
fn string(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b'"');
    let mut start = 0;
    for (at, &b) in bytes.iter().enumerate() {
        if !matches!(b, b'"' | b'\\' | 0..0x20) {
            continue;
        }
        // Writing to a Vec never fails.
        let _ = json::write_fragment(out, &bytes[start..at]);
        match b {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\t' => out.extend_from_slice(b"\\t"),
            _ => {
                let _ = std::io::Write::write_fmt(out, format_args!("\\u{b:04x}"));
            }
        }
        start = at + 1;
    }
    let _ = json::write_fragment(out, &bytes[start..]);
    out.push(b'"');
}

#[cfg(test)]
mod tests {
    use super::string;

    #[test]
    fn p2_cli_02_ncdu_names_keep_their_bytes() {
        let mut out = Vec::new();
        string(&mut out, b"a\"b\\c\nd\x01\xffe");
        assert_eq!(out, b"\"a\\\"b\\\\c\\nd\\u0001\xffe\"");
    }

    /// DEL and C1 are `\u00XX`, beside ncdu's own escapes and in a name
    /// that is not UTF-8, as a byte after one that starts no character;
    /// U+00A0 (`C2 A0`) and a `C2` that starts no C1 character stay bytes.
    #[test]
    fn p5_core_29_ncdu_names_write_del_and_c1_as_u_escapes() {
        let mut out = Vec::new();
        string(
            &mut out,
            b"\x7f\"\xc2\x9b\n\xc2\x80\x01\xc2\x9f\\\x7f\xff\xc2\x85\xc2\xa0\xc2",
        );
        assert_eq!(
            out,
            b"\"\\u007f\\\"\\u009b\\n\\u0080\\u0001\\u009f\\\\\\u007f\xff\\u0085\xc2\xa0\xc2\""
        );
    }
}
