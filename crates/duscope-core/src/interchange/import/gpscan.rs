//! GrandPerspective's scan dump, as `export --format gpscan` writes it
//! (format 7; the caller has taken the gzip off): `GrandPerspectiveScanDump`
//! → `ScanInfo` → nested `Folder` and `File` elements.
//!
//! - **The root** is the top folder's name joined onto `ScanInfo`'s
//!   `volumePath`, as GrandPerspective names it below its volume.
//! - **`size`** is the measure `fileSizeMeasure` names, `logical` (the
//!   apparent size) or `physical` (the allocated size, GrandPerspective's
//!   default, taken where the attribute is missing), and stands for both
//!   sizes; folders have none of their own. A `tally` counts files rather
//!   than bytes, and is refused.
//! - **`modified`** (RFC 3339) is the modification time; an element
//!   without it makes the tree one that holds no times
//!   ([`Arena::times_absent`]). `created` and `accessed` are not kept, an
//!   import being a basic scan. `scanTime` is when the tree was read.
//!
//! [`Arena::times_absent`]: crate::arena::Arena::times_absent
//! - **Other elements** are passed over with what is in them.

// GrandPerspective is a name, not code.
#![allow(clippy::doc_markdown)]

use std::io::{self, BufRead, Read};

use duscope_walk::Kind;
use quick_xml::events::{BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use super::{
    Builder, ImportFormat, Imported, Item, SKIP_DEPTH_MAX, SizeMeasure, invalid, read_error,
};
use crate::CoreError;

/// The most bytes one event the XML reader reads may take: a tag with its
/// attributes, a text between tags with the `<` that ends it, a comment:
/// 2 MiB, far above the longest a `.gpscan` writes (a name of 1 KiB,
/// escaped, and a few numbers and times), and room for a name of 1 MiB,
/// which is then refused with its length as from the other formats. The
/// reader holds each event whole as it reads it, so a longer one is
/// refused as it is read, whatever the file.
const EVENT_MAX: usize = 1 << 21;

/// The longest name an element may take: 256 bytes, ten times the longest
/// a `.gpscan` writes (`GrandPerspectiveScanDump`, 24). The XML reader
/// keeps the name of every element open, to check its end tag against, so
/// the elements passed over, at most [`SKIP_DEPTH_MAX`] deep, hold 1 MiB of
/// names at most, where names of up to an event each had let them hold the
/// file. A longer one is refused as its tag is read, before it is passed
/// over, whatever the file.
const ELEMENT_NAME_MAX: usize = 1 << 8;

/// Reads the tree.
pub(super) fn read(input: &mut dyn BufRead, mut tree: Builder) -> Result<Imported, CoreError> {
    let mut reader = Reader::from_reader(Metered {
        inner: input,
        left: EVENT_MAX,
    });
    let mut buf = Vec::new();
    let mut volume: Option<Vec<u8>> = None;
    let mut scanned_at = None;
    let mut measure = None;
    // Inside the file's `GrandPerspectiveScanDump`, and past its `ScanInfo`:
    // one of each, so that neither nests.
    let mut dump = false;
    let mut info = false;
    // Inside an element passed over, as deep as this, at most
    // [`SKIP_DEPTH_MAX`]: the XML reader keeps the name of each element
    // open, of at most [`ELEMENT_NAME_MAX`] bytes.
    let mut skipping = 0usize;
    loop {
        buf.clear();
        reader.get_mut().left = EVENT_MAX;
        let event = reader
            .read_event_into(&mut buf)
            .map_err(|e| xml_error(&e, reader.error_position()))?;
        if let Event::Start(e) | Event::Empty(e) = &event {
            let name = e.name();
            if name.as_ref().len() > ELEMENT_NAME_MAX {
                return Err(invalid(&format!(
                    "an element's name takes {} bytes, more than {ELEMENT_NAME_MAX}",
                    name.as_ref().len()
                )));
            }
        }
        if skipping > 0 {
            match event {
                Event::Start(_) if skipping == SKIP_DEPTH_MAX => {
                    return Err(invalid("an element nests too deep"));
                }
                Event::Start(_) => skipping += 1,
                Event::End(_) => skipping -= 1,
                Event::Eof => return Err(invalid("the file ends inside an element")),
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(e) => match e.name().as_ref() {
                "GrandPerspectiveScanDump" if dump => {
                    return Err(invalid("the file holds a second GrandPerspectiveScanDump"));
                }
                "GrandPerspectiveScanDump" => dump = true,
                "ScanInfo" if info => return Err(invalid("the file holds a second ScanInfo")),
                "ScanInfo" if dump => {
                    info = true;
                    let [path, time_of_scan, size_measure] =
                        attributes(&e, &["volumePath", "scanTime", "fileSizeMeasure"])?;
                    volume = path;
                    scanned_at = time_of_scan.as_deref().map(time).transpose()?;
                    measure = Some(size_measure_of(size_measure.as_deref())?);
                }
                "Folder" if dump => {
                    let item = folder(&e, &tree, volume.as_deref())?;
                    tree.open(&item)?;
                }
                "File" if dump && tree.depth() > 0 => {
                    tree.leaf(&file(&e)?)?;
                    skipping = 1;
                }
                _ => skipping = 1,
            },
            Event::Empty(e) => match e.name().as_ref() {
                "Folder" if dump => {
                    let item = folder(&e, &tree, volume.as_deref())?;
                    if tree.depth() == 0 {
                        // A root with nothing under it.
                        tree.open(&item)?;
                        tree.close()?;
                    } else {
                        tree.leaf(&item)?;
                    }
                }
                "File" if dump && tree.depth() > 0 => tree.leaf(&file(&e)?)?,
                "File" if dump => return Err(invalid("a File stands outside every Folder")),
                _ => {}
            },
            Event::End(e) => {
                if e.name().as_ref() == "Folder" {
                    tree.close()?;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }
    if !dump {
        return Err(invalid("the file is not a GrandPerspectiveScanDump"));
    }
    // A dump with no `ScanInfo` holds no tree, which `finish` refuses.
    tree.finish(
        ImportFormat::Gpscan,
        scanned_at,
        Some(measure.unwrap_or(SizeMeasure::Allocated)),
    )
}

/// The measure `fileSizeMeasure` names: `physical` where it is missing, as
/// GrandPerspective measures by default; a `tally` is refused.
fn size_measure_of(name: Option<&[u8]>) -> Result<SizeMeasure, CoreError> {
    match name {
        None | Some(b"physical") => Ok(SizeMeasure::Allocated),
        Some(b"logical") => Ok(SizeMeasure::Apparent),
        Some(b"tally") => Err(invalid(
            "the .gpscan measures its files by tally, a count of files rather than their bytes, \
             which an import cannot size: save the scan again in GrandPerspective with the \
             logical or the physical file size measure",
        )),
        Some(other) => Err(invalid(&format!(
            "the .gpscan's fileSizeMeasure {:?} is none of logical, physical or tally",
            String::from_utf8_lossy(&other[..other.len().min(64)])
        ))),
    }
}

/// A folder; the top one named by its path below the volume.
fn folder(e: &BytesStart<'_>, tree: &Builder, volume: Option<&[u8]>) -> Result<Item, CoreError> {
    let [name, modified] = attributes(e, &["name", "modified"])?;
    let name = name.ok_or_else(|| invalid("a Folder has no name"))?;
    let name = if tree.depth() == 0 {
        root_path(volume, &name)
    } else {
        name
    };
    let mut item = Item::new(name, Kind::Dir);
    item.mtime_ns = modified.as_deref().map(time).transpose()?;
    Ok(item)
}

/// A file.
fn file(e: &BytesStart<'_>) -> Result<Item, CoreError> {
    let [name, size, modified] = attributes(e, &["name", "size", "modified"])?;
    let name = name.ok_or_else(|| invalid("a File has no name"))?;
    let size = match size {
        Some(size) => std::str::from_utf8(&size)
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| invalid("a File's size is not a whole number"))?,
        None => 0,
    };
    let mut item = Item::new(name, Kind::File);
    item.apparent = size;
    item.allocated = size;
    item.mtime_ns = modified.as_deref().map(time).transpose()?;
    Ok(item)
}

/// The values of the attributes named `keys`, in that order, unescaped.
fn attributes<const N: usize>(
    e: &BytesStart<'_>,
    keys: &[&str; N],
) -> Result<[Option<Vec<u8>>; N], CoreError> {
    let mut values: [Option<Vec<u8>>; N] = std::array::from_fn(|_| None);
    for attr in e.attributes() {
        let attr = attr.map_err(|e| invalid(&format!("an attribute is malformed: {e}")))?;
        if let Some(i) = keys.iter().position(|k| *k == attr.key.as_ref()) {
            let value = attr
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(|e| invalid(&format!("an attribute's value is malformed: {e}")))?;
            values[i] = Some(value.into_owned().into_bytes());
        }
    }
    Ok(values)
}

/// The root's path: `name` below `volume`, or `name` itself when it is
/// absolute or no volume is given.
fn root_path(volume: Option<&[u8]>, name: &[u8]) -> Vec<u8> {
    match volume {
        Some(volume) if !name.starts_with(b"/") => {
            let mut path = volume.to_vec();
            if !name.is_empty() {
                if !path.ends_with(b"/") {
                    path.push(b'/');
                }
                path.extend_from_slice(name);
            }
            path
        }
        _ => name.to_vec(),
    }
}

/// An RFC 3339 time, in Unix nanoseconds: one past 2262, or before 1677,
/// at the end of the range an `i64` holds, as the walk saturates one.
fn time(text: &[u8]) -> Result<i64, CoreError> {
    let not = || {
        invalid(&format!(
            "{:?} is not an RFC 3339 time, as a .gpscan of format 7 writes",
            String::from_utf8_lossy(&text[..text.len().min(64)])
        ))
    };
    let stamp: jiff::Timestamp = std::str::from_utf8(text)
        .map_err(|_| not())?
        .parse()
        .map_err(|_| not())?;
    let ns = stamp.as_nanosecond();
    Ok(i64::try_from(ns).unwrap_or(if ns < 0 { i64::MIN } else { i64::MAX }))
}

/// A quick-xml error: the file's, or the XML's.
fn xml_error(error: &quick_xml::Error, at: u64) -> CoreError {
    match error {
        quick_xml::Error::Io(e)
            if e.get_ref()
                .is_some_and(<dyn std::error::Error + Send + Sync>::is::<EventPassed>) =>
        {
            invalid(&format!(
                "an element, or a text between elements, takes more than {EVENT_MAX} bytes"
            ))
        }
        quick_xml::Error::Io(e) => read_error(e),
        e => invalid(&format!("the XML is malformed at byte {at}: {e}")),
    }
}

/// The file, as the XML reader reads it: at most `left` bytes more, which
/// the read loop sets to [`EVENT_MAX`] before each event, then a failure.
struct Metered<'a> {
    inner: &'a mut dyn BufRead,
    left: usize,
}

impl Read for Metered<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = {
            let buf = self.fill_buf()?;
            let n = buf.len().min(out.len());
            out[..n].copy_from_slice(&buf[..n]);
            n
        };
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Metered<'_> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.left == 0 {
            return Err(io::Error::other(EventPassed));
        }
        let buf = self.inner.fill_buf()?;
        Ok(&buf[..buf.len().min(self.left)])
    }

    fn consume(&mut self, n: usize) {
        self.left = self.left.saturating_sub(n);
        self.inner.consume(n);
    }
}

/// Past [`EVENT_MAX`] in one event.
#[derive(Debug)]
struct EventPassed;

impl std::fmt::Display for EventPassed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("an XML event past its limit")
    }
}

impl std::error::Error for EventPassed {}
