//! GrandPerspective's scan dump, format 7: gzip-compressed XML,
//! `GrandPerspectiveScanDump` → `ScanInfo` → nested `Folder` and `File`.
//!
//! - **The measure** is `physical` (bytes on disk) or `logical` (apparent
//!   bytes), as GrandPerspective names them. A folder has no size of its
//!   own in the format, so the files add up to duscope's folder totals less
//!   the bytes each folder takes itself. A file whose bytes count at
//!   another entry is left out: under both, a later link of a hard-linked
//!   file, which GrandPerspective's own scan counts once too; under
//!   `physical`, also a clone whose shared blocks are charged to another
//!   member.
//! - **Zero-size entries are left out**, a file of no bytes and a folder
//!   with none under it, as GrandPerspective drops them; a folder whose
//!   only bytes are its own is written, with nothing in it. A folder's
//!   files come before its folders, the order the index already has.
//! - **Times** are RFC 3339 with a `Z`, whole seconds: `created` is the
//!   creation time, or the modification time where the scan has none;
//!   `accessed` is left out where the scan did not collect it. The export
//!   of an import whose file held no times ([`Index::times_absent`]) writes
//!   none, as that file did: a date of 1970 would be read back as a real
//!   one.
//! - **Names** are UTF-8 (a name that is not is read lossily), with `&`,
//!   `<` and `"` escaped, tab, line feed and carriage return written as a
//!   space and other control characters as `?`, as GrandPerspective writes
//!   them; so is any other character XML 1.0 cannot hold (U+FFFE, U+FFFF),
//!   which would stop a strict reader.
//! - **The root folder** is named by its path below its volume's mount
//!   point, which `ScanInfo` gives with the volume's size and free space
//!   at the scan's start, and `""` at the mount point itself, as
//!   GrandPerspective names the folder of a whole volume: a reader joins
//!   the name to `volumePath`. `flags` marks a hard-linked file (2).

// GrandPerspective is a name, not code.
#![allow(clippy::doc_markdown)]

use std::io::Write;

use flate2::Compression;
use flate2::write::GzEncoder;

use super::{Row, walk};
use crate::CoreError;
use crate::index::Index;
use crate::query::timegrammar::iso8601;

/// GrandPerspective's flag for a hard-linked file.
const HARDLINKED: u32 = 2;

/// What `ScanInfo` says, and the measure.
#[derive(Debug, Clone)]
pub struct GpscanOpts {
    /// Apparent bytes (`logical`) rather than bytes on disk (`physical`).
    pub apparent: bool,
    /// The mount point of the root's volume.
    pub volume_path: Vec<u8>,
    /// The volume's size.
    pub volume_size: u64,
    /// Its free space at the scan's start.
    pub free_space: u64,
    /// When the scan was taken, ns.
    pub scan_time_ns: i64,
    /// The writing program's version, for `appVersion`.
    pub app_version: &'static str,
}

/// Writes the entries from `base` down to `out`, gzipped.
///
/// # Errors
///
/// When the index cannot be read or `out` written.
pub fn write(
    index: &Index,
    base: u32,
    opts: &GpscanOpts,
    out: &mut dyn Write,
) -> Result<(), CoreError> {
    write_counted(index, base, opts, out).map(|_| ())
}

/// [`write()`], and the rows it wrote: its folders and files, the entries
/// the format leaves out not counted.
///
/// # Errors
///
/// As [`write()`].
pub fn write_counted(
    index: &Index,
    base: u32,
    opts: &GpscanOpts,
    out: &mut dyn Write,
) -> Result<u64, CoreError> {
    let mut gz = GzEncoder::new(out, Compression::default());
    write!(
        gz,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <GrandPerspectiveScanDump appVersion=\"{}\" formatVersion=\"7\">\n\
         <ScanInfo volumePath=\"{}\" volumeSize=\"{}\" freeSpace=\"{}\" scanTime=\"{}\" \
         fileSizeMeasure=\"{}\">\n",
        opts.app_version,
        escape(&opts.volume_path),
        opts.volume_size,
        opts.free_space,
        iso8601(opts.scan_time_ns),
        if opts.apparent { "logical" } else { "physical" },
    )?;
    let dated = !index.times_absent();
    let size = |row: &Row| match (row.dir, opts.apparent) {
        (Some(dir), true) => dir.cum_apparent,
        (Some(dir), false) => dir.cum_allocated,
        (None, true) => row.apparent,
        (None, false) => row.allocated,
    };
    let mut open: Vec<u32> = Vec::new();
    // Inside a folder left out, until its last id.
    let mut skip_until: Option<u32> = None;
    let mut rows = 0;
    walk(index, base, |row| {
        if skip_until.is_some_and(|last| row.id <= last) {
            return Ok(());
        }
        skip_until = None;
        while open.last().is_some_and(|&last| last < row.id) {
            gz.write_all(b"</Folder>\n")?;
            open.pop();
        }
        if let Some(dir) = row.dir {
            // GrandPerspective leaves out an empty folder; the root stays,
            // or the file would hold no tree.
            if size(row) == 0 && row.id != base {
                skip_until = Some(dir.last_id);
                return Ok(());
            }
            let name = if row.id == base {
                root_name(&row.name, &opts.volume_path)
            } else {
                row.name.clone()
            };
            write!(gz, "<Folder name=\"{}\"", escape(&name))?;
            rows += 1;
            if dated {
                times(&mut gz, row)?;
            }
            gz.write_all(b">\n")?;
            open.push(dir.last_id);
            return Ok(());
        }
        let elsewhere = if opts.apparent {
            row.later_link
        } else {
            !row.charged
        };
        if size(row) == 0 || elsewhere {
            return Ok(());
        }
        write!(
            gz,
            "<File name=\"{}\" size=\"{}\"",
            escape(&row.name),
            size(row)
        )?;
        rows += 1;
        // A link count the scan did not record is a hard link's all the
        // same: the scan grouped its links.
        if row.nlink.map_or(row.inode.is_some(), |n| n > 1) {
            write!(gz, " flags=\"{HARDLINKED}\"")?;
        }
        if dated {
            times(&mut gz, row)?;
        }
        gz.write_all(b"/>\n")?;
        Ok(())
    })?;
    for _ in &open {
        gz.write_all(b"</Folder>\n")?;
    }
    gz.write_all(b"</ScanInfo>\n</GrandPerspectiveScanDump>\n")?;
    gz.finish()?;
    Ok(rows)
}

/// A row's `created`, `modified` and `accessed` attributes.
fn times(out: &mut impl Write, row: &Row) -> std::io::Result<()> {
    let created = row.btime_ns.unwrap_or(row.mtime_ns);
    write!(
        out,
        " created=\"{}\" modified=\"{}\"",
        iso8601(created),
        iso8601(row.mtime_ns)
    )?;
    if let Some(atime) = row.atime_ns {
        write!(out, " accessed=\"{}\"", iso8601(atime))?;
    }
    Ok(())
}

/// The root folder's name, as GrandPerspective writes it: `""` at the
/// volume's mount point itself (`/` on `/` among them), its path below the
/// mount point otherwise, which a reader joins to `volumePath`. A path not
/// below the mount point is written whole: an absolute name is read as it
/// is.
fn root_name(path: &[u8], volume: &[u8]) -> Vec<u8> {
    let mount = volume.strip_suffix(b"/").unwrap_or(volume);
    let below = path.strip_prefix(mount).and_then(|rest| match rest {
        b"" => Some(rest),
        _ => rest.strip_prefix(b"/"),
    });
    below.unwrap_or(path).to_vec()
}

/// A character of a name as a `.gpscan` holds it: tab, line feed and
/// carriage return as a space, as GrandPerspective writes them, and DEL
/// and every character outside XML 1.0's `Char` production (any other
/// control character, U+FFFE, U+FFFF) as `?`, so that the file is XML a
/// strict reader takes.
fn held(c: char) -> char {
    match c {
        '\t' | '\n' | '\r' => ' ',
        '\u{7f}' => '?',
        ' '..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'.. => c,
        _ => '?',
    }
}

/// `name` as a `.gpscan` holds it, before XML's escapes: UTF-8 (a name
/// that is not is read lossily), each character as [`held`] gives it.
/// `diff` matches the names of a `.gpscan`'s import with it.
pub(crate) fn spelled(name: &[u8]) -> String {
    String::from_utf8_lossy(name).chars().map(held).collect()
}

/// `bytes` as GrandPerspective writes an attribute value.
fn escape(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    for c in text.chars().map(held) {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{escape, root_name};

    #[test]
    fn p2_cli_02_gpscan_names_are_escaped_as_grandperspective_writes_them() {
        assert_eq!(escape(b"a&b<c\"d\te\x01f>"), "a&amp;b&lt;c&quot;d e?f>");
        assert_eq!(escape(b"caf\xc3\xa9 \xff"), "caf\u{e9} \u{fffd}");
        assert_eq!(root_name(b"/Users/a/b", b"/"), b"Users/a/b");
        assert_eq!(root_name(b"/Volumes/X/b", b"/Volumes/X"), b"b");
        assert_eq!(root_name(b"/Volumes/X", b"/Volumes/X"), b"");
        assert_eq!(root_name(b"/", b"/"), b"");
    }
}
