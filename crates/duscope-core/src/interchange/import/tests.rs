use std::io::Write;

use duscope_walk::{DirId, Kind, Skip};
use flate2::Compression;
use flate2::write::GzEncoder;

use super::{
    CoreError, DECOMPRESSED_CAP, DEPTH_MAX, ENTRIES_MAX, ENTRY_BYTES, ImportFormat, Imported,
    LEVEL_BYTES, Origin, import, import_capped, import_within,
};
use crate::rollup::roll_up;

fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}

/// The root's totals after the roll-up: apparent, allocated, files, dirs.
fn totals(imported: &mut Imported) -> (u64, u64, u32, u32) {
    roll_up(&mut imported.arena);
    let root = imported.arena.dir(DirId::ROOT);
    (
        root.cum_apparent,
        root.cum_allocated,
        root.n_files,
        root.n_dirs,
    )
}

fn names(imported: &Imported) -> Vec<Vec<u8>> {
    imported.arena.entries().map(|e| e.name.to_vec()).collect()
}

fn refused(input: &[u8], format: Option<ImportFormat>) -> String {
    match import(input, format) {
        Err(CoreError::ImportInvalid(why)) => why,
        Err(other) => panic!("not ImportInvalid: {other:?}"),
        Ok(_) => panic!("imported: {}", String::from_utf8_lossy(input)),
    }
}

const NCDU: &[u8] = br#"[1,2,{"progname":"ncdu","progver":"2.9.2","timestamp":1800000000,"extra":{"a":[1,{"b":null}]}},
[{"name":"/home/a","asize":4096,"dsize":4096,"dev":66},
{"name":"one","asize":100,"dsize":4096,"ino":7,"nlink":2,"mtime":1700000000},
{"name":"two","asize":100,"dsize":4096,"ino":7,"nlink":2},
{"name":"caf\u00e9 \"q\" \ud83d\ude00 \u0001","asize":5,"dsize":0},
{"name":"rawFF","notreg":true},
{"name":"gone","read_error":true},
{"name":"proc","excluded":"kernfs"},
{"name":"big.iso","excluded":"pattern"},
{"name":"cachedir","excluded":"pattern","mode":16877},
[{"name":"sub","asize":4096,"dsize":4096,"read_error":true}],
[{"name":"other","asize":10,"dsize":4096,"dev":67},
{"name":"x","asize":1,"dsize":4096,"ino":7,"hlnkc":true}]]]
"#;

/// [`NCDU`], with a name that is not UTF-8.
fn ncdu() -> Vec<u8> {
    let at = NCDU.windows(5).position(|w| w == b"rawFF").unwrap();
    let mut bytes = NCDU.to_vec();
    bytes.splice(at + 3..at + 5, [0xff]);
    bytes
}

#[test]
fn p2_cli_03_ncdu_reads_into_the_events_of_a_walk() {
    let mut imported = import(&ncdu()[..], None).unwrap();
    assert_eq!(imported.format, ImportFormat::Ncdu);
    assert_eq!(imported.root, b"/home/a");
    assert_eq!(imported.scanned_at, Some(1_800_000_000_000_000_000));
    assert_eq!(
        (
            imported.unreadable_dirs,
            imported.entry_errors,
            imported.skipped_dirs,
            imported.excluded,
            imported.mounts_excluded,
        ),
        (1, 1, 2, 2, 1)
    );
    let names = names(&imported);
    assert_eq!(names[0], b"a");
    assert!(names.contains(&"café \"q\" 😀 \x01".as_bytes().to_vec()));
    assert!(names.contains(&b"raw\xff".to_vec()));
    // The file that could not be read is an error, not an entry; what a
    // pattern excluded is counted, and listed only as a directory.
    assert!(!names.contains(&b"gone".to_vec()));
    assert!(!names.contains(&b"big.iso".to_vec()));
    let kinds: Vec<Kind> = imported.arena.entries().map(|e| e.kind).collect();
    assert_eq!(kinds.iter().filter(|k| **k == Kind::Dir).count(), 5);
    assert!(kinds.contains(&Kind::Unknown));
    let skipped: Vec<Skip> = imported.arena.skipped().values().copied().collect();
    assert!(skipped.contains(&Skip::Kernel) && skipped.contains(&Skip::Excluded));
    // `one` and `two` share inode 7 on device 66 and count once; `x`, on
    // device 67, is inode 7 of another device.
    let (apparent, allocated, files, dirs) = totals(&mut imported);
    assert_eq!(files, 5);
    assert_eq!(dirs, 4);
    assert_eq!(apparent, 4096 + 100 + 5 + 4096 + 10 + 1);
    assert_eq!(allocated, 4096 + 4096 + 4096 + 4096 + 4096);
}

#[test]
fn p2_cli_03_gdu_directory_sizes_come_from_the_entries() {
    // gdu writes a directory's cumulative sizes and an item count.
    let gdu = br#"[1,2,{"progname":"gdu","progver":"v5.31.0","timestamp":1800000000},
[{"name":"/srv","asize":999999,"dsize":999999,"items":4,"mtime":1700000000},
{"name":"f","asize":10,"dsize":4096},
[{"name":"d","asize":888888,"dsize":888888,"items":2},
{"name":"g","asize":20,"dsize":4096},
{"name":"h","ino":5,"hlnkc":true,"asize":30,"dsize":4096},
{"name":"i","ino":5,"hlnkc":true,"asize":30,"dsize":4096}]]]"#;
    let mut imported = import(&gdu[..], None).unwrap();
    assert_eq!(imported.format, ImportFormat::Gdu);
    let (apparent, allocated, files, dirs) = totals(&mut imported);
    assert_eq!((files, dirs), (4, 1));
    assert_eq!(apparent, 10 + 20 + 30);
    assert_eq!(allocated, 3 * 4096);
    // Asked for as ncdu's, the directories keep their sizes.
    let mut as_ncdu = import(&gdu[..], Some(ImportFormat::Ncdu)).unwrap();
    assert_eq!(totals(&mut as_ncdu).0, 999_999 + 10 + 888_888 + 20 + 30);
}

const GPSCAN: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<GrandPerspectiveScanDump appVersion="3.8.1" formatVersion="7">
<ScanInfo volumePath="/" volumeSize="1000" freeSpace="10" scanTime="2027-01-15T08:00:00Z" fileSizeMeasure="physical">
<Folder name="Users/a" created="2027-01-15T08:00:00Z" modified="2027-01-15T08:00:00Z">
<File name="say &quot;hi&quot; &amp; bye" size="8192" modified="2026-01-01T00:00:00Z"/>
<Unknown><File name="ignored" size="1"/></Unknown>
<Folder name="sub" modified="2027-01-15T08:00:00Z">
<File name="x" size="4096" modified="2027-01-15T08:00:00Z" flags="2"/>
</Folder>
<Folder name="empty"/>
</Folder>
</ScanInfo>
</GrandPerspectiveScanDump>
"#;

#[test]
fn p2_cli_03_a_gpscan_reads_gzipped_or_not() {
    for input in [GPSCAN.to_vec(), gzip(GPSCAN)] {
        let mut imported = import(&input[..], None).unwrap();
        assert_eq!(imported.format, ImportFormat::Gpscan);
        assert_eq!(imported.root, b"/Users/a");
        assert_eq!(imported.scanned_at, Some(1_800_000_000_000_000_000));
        let names = names(&imported);
        assert!(names.contains(&b"say \"hi\" & bye".to_vec()));
        assert!(!names.contains(&b"ignored".to_vec()));
        let (apparent, allocated, files, dirs) = totals(&mut imported);
        assert_eq!((files, dirs), (2, 2));
        assert_eq!((apparent, allocated), (8192 + 4096, 8192 + 4096));
    }
}

#[test]
fn p2_cli_03_gzip_is_read_whatever_the_format_and_capped() {
    let mut imported = import(&gzip(&ncdu())[..], None).unwrap();
    assert_eq!(totals(&mut imported).2, 5);
    // Past the cap: refused, not read on.
    let big = gzip(&vec![b' '; 4096]);
    match import_capped(&big[..], None, 1024) {
        Err(CoreError::ImportInvalid(why)) => assert!(why.contains("cap"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(DECOMPRESSED_CAP, 1 << 30);
    // A damaged stream.
    let mut damaged = gzip(&ncdu());
    let mid = damaged.len() / 2;
    damaged[mid] ^= 0xff;
    damaged.truncate(mid + 4);
    assert!(matches!(
        import(&damaged[..], None),
        Err(CoreError::ImportInvalid(_))
    ));
}

#[test]
fn p2_cli_03_what_is_not_a_tree_is_refused() {
    let cases: &[(&[u8], &str)] = &[
        (b"", "empty"),
        (b"hello", "neither"),
        (br#"[2,0,{},[{"name":"/"}]]"#, "major"),
        (br#"[1,0,{},[{"name":"/"}]"#, "ends early"),
        (br#"[1,0,{},[{"name":"/"}]] x"#, "follows"),
        (br#"[1,0,{},{"name":"/"}]"#, "root"),
        (br#"[1,0,{},[{"asize":1}]]"#, "no name"),
        (br#"[1,0,{},[{"name":"/"},{"name":"a/b"}]]"#, "slash"),
        (br#"[1,0,{},[{"name":"/"},{"name":".."}]]"#, "not a name"),
        (br#"[1,0,{},[{"name":"/"},{"name":"a"},{"name":"a"}]]"#, "twice"),
        (br#"[1,0,{},[{"name":"/"},{"name":"a","asize":-1}]]"#, "0 or more"),
        (br#"[1,0,{},[{"name":"/"},{"name":"a","asize":1.5}]]"#, "0 or more"),
        (br#"[1,0,{},[{"name":"/","x":[[[}]]]]"#, "bracket"),
        (
            br#"[1,0,{},[{"name":"/"},{"name":"a","asize":9223372036854775807},{"name":"b","asize":1}]]"#,
            "8 EiB",
        ),
        (br#"[1,0,{},[{"name":"/\q"}]]"#, "escape"),
        (b"<x/>", "not a GrandPerspectiveScanDump"),
        (
            br#"<GrandPerspectiveScanDump><ScanInfo><Folder name="/"><File name="f" size="x"/></Folder></ScanInfo></GrandPerspectiveScanDump>"#,
            "whole number",
        ),
        (
            br#"<GrandPerspectiveScanDump><ScanInfo><Folder name="/" modified="yesterday"></Folder></ScanInfo></GrandPerspectiveScanDump>"#,
            "RFC 3339",
        ),
        (
            br#"<GrandPerspectiveScanDump><ScanInfo><Folder name="/"></ScanInfo></GrandPerspectiveScanDump>"#,
            "malformed",
        ),
    ];
    for (input, why) in cases {
        let got = refused(input, None);
        assert!(
            got.contains(why),
            "{}: {got}",
            String::from_utf8_lossy(input)
        );
    }
    // A deep tree reads without recursing.
    let depth = 20_000;
    let mut deep = b"[1,0,{},".to_vec();
    for i in 0..depth {
        deep.extend_from_slice(
            format!(r#"[{{"name":"{}"}},"#, if i == 0 { "/" } else { "d" }).as_bytes(),
        );
    }
    deep.extend_from_slice(br#"{"name":"leaf","asize":1}"#);
    deep.extend(std::iter::repeat_n(b']', depth + 1));
    let mut imported = import(&deep[..], None).unwrap();
    let (apparent, _, files, dirs) = totals(&mut imported);
    assert_eq!((apparent, files), (1, 1));
    assert_eq!(dirs as usize, depth - 1);
}

/// A reader that gives a byte at a time.
struct Trickle<'a>(&'a [u8]);

impl std::io::Read for Trickle<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let Some((&first, rest)) = self.0.split_first() else {
            return Ok(0);
        };
        buf[0] = first;
        self.0 = rest;
        Ok(1)
    }
}

#[test]
fn p2_cli_03_names_decode_and_short_reads_still_show_the_format() {
    // A high surrogate without its low half is U+FFFD, and what follows it
    // is read on its own.
    let json = br#"[1,0,{},[{"name":"/"},{"name":"a\ud800\u0041"},{"name":"b\ud800\n"},{"name":"c\udc00"}]]"#;
    let imported = import(&json[..], None).unwrap();
    let names = names(&imported);
    for want in ["a\u{fffd}A", "b\u{fffd}\n", "c\u{fffd}"] {
        assert!(
            names.contains(&want.as_bytes().to_vec()),
            "{want:?}: {names:?}"
        );
    }
    // A byte-order mark, the format named or not.
    let bom = [&b"\xef\xbb\xbf"[..], &ncdu()].concat();
    for format in [None, Some(ImportFormat::Ncdu)] {
        assert!(import(&bom[..], format).is_ok(), "{format:?}");
    }
    // A reader that gives a byte at a time: gzip and the mark still show.
    let mut imported = import(Trickle(&gzip(&bom)), None).unwrap();
    assert_eq!(totals(&mut imported).2, 5);
}

/// The kinds of entry a name of the file can be: each reaches the saved
/// scan by its own route (a file's row, a directory's row, a directory the
/// tool did not enter, and `scan_errors` for an entry it could not read).
const KINDS: [&str; 5] = ["file", "dir", "empty dir", "skipped dir", "unreadable"];

/// An ncdu export (gdu's when `progname` is `gdu`) of `root`, holding an
/// entry of `kind` named `name`, beside entries of short names.
fn ncdu_with(progname: &str, root: &[u8], kind: &str, name: &[u8]) -> Vec<u8> {
    let root = String::from_utf8(root.to_vec()).unwrap();
    let name = String::from_utf8(name.to_vec()).unwrap();
    let entry = match kind {
        "file" => format!(r#"{{"name":"{name}","asize":1,"dsize":4096}}"#),
        "dir" => format!(r#"[{{"name":"{name}"}},{{"name":"f","asize":1,"dsize":4096}}]"#),
        "empty dir" => format!(r#"[{{"name":"{name}"}}]"#),
        "skipped dir" => format!(r#"{{"name":"{name}","excluded":"otherfs"}}"#),
        "unreadable" => format!(r#"{{"name":"{name}","read_error":true}}"#),
        _ => unreachable!("{kind}"),
    };
    format!(
        r#"[1,2,{{"progname":"{progname}","timestamp":1800000000}},
[{{"name":"{root}","asize":4096,"dsize":4096}},
{{"name":"a","asize":1,"dsize":4096}},
[{{"name":"sub"}},{entry},{{"name":"b","asize":2,"dsize":4096}}]]]"#
    )
    .into_bytes()
}

/// A `.gpscan` of the folder `folder` below the volume `volume`, holding
/// an entry of `kind` named `name` (a `.gpscan` has no entries skipped or
/// unreadable: those kinds are files there).
fn gpscan_with(volume: &[u8], folder: &[u8], kind: &str, name: &[u8]) -> Vec<u8> {
    let volume = String::from_utf8(volume.to_vec()).unwrap();
    let folder = String::from_utf8(folder.to_vec()).unwrap();
    let name = String::from_utf8(name.to_vec()).unwrap();
    let entry = match kind {
        "dir" => format!(r#"<Folder name="{name}"><File name="f" size="1"/></Folder>"#),
        "empty dir" => format!(r#"<Folder name="{name}"/>"#),
        _ => format!(r#"<File name="{name}" size="1"/>"#),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<GrandPerspectiveScanDump appVersion="3.8.1" formatVersion="7">
<ScanInfo volumePath="{volume}" scanTime="2027-01-15T08:00:00Z" fileSizeMeasure="physical">
<Folder name="{folder}"><File name="a" size="1"/><Folder name="sub">{entry}<File name="b" size="2"/></Folder></Folder>
</ScanInfo>
</GrandPerspectiveScanDump>
"#
    )
    .into_bytes()
}

/// Each format's file of `root` (for a `.gpscan`, its volume and folder)
/// with an entry of `kind` named `name`.
fn every_format(root: &[u8], kind: &str, name: &[u8]) -> [(ImportFormat, Vec<u8>); 3] {
    let at = root.iter().rposition(|&b| b == b'/').unwrap();
    let (volume, folder) = if at == 0 {
        (&b"/"[..], &root[1..])
    } else {
        (&root[..at], &root[at + 1..])
    };
    [
        (ImportFormat::Ncdu, ncdu_with("ncdu", root, kind, name)),
        (ImportFormat::Gdu, ncdu_with("gdu", root, kind, name)),
        (
            ImportFormat::Gpscan,
            gpscan_with(volume, folder, kind, name),
        ),
    ]
}

/// A path of `len` bytes: components of 200 bytes, as a filesystem allows,
/// below `/`, the last one shorter.
fn long_path(len: usize) -> Vec<u8> {
    let mut path = Vec::new();
    while path.len() + 201 < len {
        path.push(b'/');
        path.extend([b'd'; 200]);
    }
    path.push(b'/');
    path.resize(len, b'e');
    path
}

/// A name of 1,024 bytes, the longest a saved scan's reader reads, is
/// imported in every format and as every kind of entry; one byte more is
/// refused as the file is read, with a message that says how long the
/// name is and what the limit is.
#[test]
fn p5_sec_16_a_name_of_1_kib_imports_and_one_byte_more_is_refused() {
    assert_eq!(crate::index::reader::NAME_BYTES, 1024);
    for kind in KINDS {
        for len in [1024, 1025] {
            let name = vec![b'n'; len];
            for (format, file) in every_format(b"/srv/imported", kind, &name) {
                let what = format!("{} {kind} {len}", format.as_str());
                if len == 1024 {
                    let imported =
                        import(&file[..], None).unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert_eq!(imported.format, format, "{what}");
                    let saved = names(&imported).contains(&name);
                    // An entry the tool could not read is an error of its
                    // directory, not an entry.
                    assert_eq!(
                        saved,
                        kind != "unreadable" || format == ImportFormat::Gpscan,
                        "{what}"
                    );
                } else {
                    let why = refused(&file, None);
                    assert!(
                        why.starts_with(&format!("the name \"{}\"", "n".repeat(64)))
                            && why.ends_with(
                                "takes 1025 bytes, more than 1024, the longest a saved scan reads"
                            ),
                        "{what}: {why}"
                    );
                }
            }
        }
    }
}

/// A root whose path takes 4,096 bytes, the longest a saved scan's reader
/// reads in the root's row, is imported in every format; one byte more is
/// refused as the file is read. The whole path counts, not its last
/// component alone: in a `.gpscan`, the volume's path and the folder's
/// name joined.
#[test]
fn p5_sec_16_a_root_path_of_4_kib_imports_and_one_byte_more_is_refused() {
    assert_eq!(
        usize::try_from(crate::index::reader::NAME_LENGTH).unwrap(),
        4096
    );
    for len in [4096, 4097] {
        let root = long_path(len);
        assert_eq!(root.len(), len);
        assert!(root.rsplit(|&b| b == b'/').all(|part| part.len() <= 200));
        for (format, file) in every_format(&root, "file", b"x") {
            let what = format!("{} {len}", format.as_str());
            if len == 4096 {
                let imported = import(&file[..], None).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(imported.root, root, "{what}");
            } else {
                let why = refused(&file, None);
                assert!(
                    why.starts_with("the root's path \"/ddd")
                        && why.ends_with(
                            "takes 4097 bytes, more than 4096, the longest a saved scan reads"
                        ),
                    "{what}: {why}"
                );
            }
        }
        // A .gpscan's folder named by its whole path.
        let file = gpscan_with(b"/", &root, "file", b"x");
        match len {
            4096 => assert_eq!(import(&file[..], None).unwrap().root, root),
            _ => assert!(refused(&file, None).contains("takes 4097 bytes, more than 4096")),
        }
        // As the caller checks the root once it is absolute.
        assert_eq!(super::check_root(&root).is_ok(), len == 4096);
    }
    match super::check_root(&long_path(5000)) {
        Err(CoreError::ImportInvalid(why)) => {
            assert!(why.contains("takes 5000 bytes, more than 4096"), "{why}");
        }
        other => panic!("{other:?}"),
    }
}

/// `file` with its one name of `name.len()` letters `n` replaced by the
/// bytes of `name`, UTF-8 or not.
fn renamed(file: &[u8], name: &[u8]) -> Vec<u8> {
    let quoted = format!("\"{}\"", "n".repeat(name.len())).into_bytes();
    let at = file
        .windows(quoted.len())
        .position(|w| w == quoted)
        .unwrap()
        + 1;
    let mut file = file.to_vec();
    file.splice(at..at + name.len(), name.iter().copied());
    file
}

/// A path of `len` bytes, an even number, below `/`, of components of
/// "é", two bytes each: pairs of 100 "é" and then two shorter ones, so
/// that it holds about half as many characters as bytes.
fn wide_path(len: usize) -> Vec<u8> {
    assert_eq!(len % 2, 0);
    let mut path = String::new();
    while len - path.len() > 2 * 201 + 4 {
        for _ in 0..2 {
            path.push('/');
            path.push_str(&"é".repeat(100));
        }
    }
    let left = (len - path.len() - 2) / 2;
    for n in [left / 2, left - left / 2] {
        path.push('/');
        path.push_str(&"é".repeat(n));
    }
    path.into_bytes()
}

/// A name's limit is of bytes, not characters. 512 "é" take 1,024 bytes
/// and import, 513 take 1,026 and are refused, in every format and as
/// every kind of entry. And in ncdu's and gdu's JSON, which hold names that
/// are not UTF-8, so are 512 truncated three-byte sequences (`e2 82`: one
/// character each to a lossy decoding, which then takes three bytes for
/// it), 1,024 bytes, and the same with an `n` more, 1,025.
#[test]
fn p5_sec_16_a_name_is_held_to_1_kib_of_bytes_not_characters() {
    let truncated = b"\xe2\x82".repeat(512);
    assert_eq!(String::from_utf8_lossy(&truncated).chars().count(), 512);
    assert_eq!(String::from_utf8_lossy(&truncated).len(), 1536);
    for kind in KINDS {
        for count in [512, 513] {
            let name = "é".repeat(count).into_bytes();
            for (format, file) in every_format(b"/srv/imported", kind, &name) {
                let what = format!("{} {kind} {count}×é", format.as_str());
                if count == 512 {
                    let imported =
                        import(&file[..], None).unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert_eq!(
                        names(&imported).contains(&name),
                        kind != "unreadable" || format == ImportFormat::Gpscan,
                        "{what}"
                    );
                } else {
                    let why = refused(&file, None);
                    assert!(
                        why.starts_with("the name \"éé")
                            && why.ends_with(
                                "takes 1026 bytes, more than 1024, the longest a saved scan reads"
                            ),
                        "{what}: {why}"
                    );
                }
            }
        }
        for len in [1024, 1025] {
            let mut name = truncated.clone();
            name.resize(len, b'n');
            for progname in ["ncdu", "gdu"] {
                let what = format!("{progname} {kind} {len} not UTF-8");
                let file = ncdu_with(progname, b"/srv/imported", kind, &vec![b'n'; len]);
                let file = renamed(&file, &name);
                if len == 1024 {
                    let imported =
                        import(&file[..], None).unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert_eq!(
                        names(&imported).contains(&name),
                        kind != "unreadable",
                        "{what}"
                    );
                } else {
                    let why = refused(&file, None);
                    assert!(
                        why.starts_with("the name \"")
                            && why.ends_with(
                                "takes 1025 bytes, more than 1024, the longest a saved scan reads"
                            ),
                        "{what}: {why}"
                    );
                }
            }
        }
    }
}

/// A root's limit is of bytes too: a path of components of "é" that takes
/// 4,096 bytes, some 2,060 characters, imports in every format (and as a
/// `.gpscan`'s folder named by the whole path); one of 4,098 bytes is
/// refused.
#[test]
fn p5_sec_16_a_root_path_is_held_to_4_kib_of_bytes_not_characters() {
    for len in [4096, 4098] {
        let root = wide_path(len);
        assert_eq!(root.len(), len);
        assert!(std::str::from_utf8(&root).unwrap().chars().count() < 2100);
        assert!(
            root[1..]
                .split(|&b| b == b'/')
                .all(|part| !part.is_empty() && part.len() <= 202)
        );
        let mut files = Vec::from(every_format(&root, "file", b"x"));
        files.push((ImportFormat::Gpscan, gpscan_with(b"/", &root, "file", b"x")));
        for (format, file) in files {
            let what = format!("{} {len}", format.as_str());
            if len == 4096 {
                let imported = import(&file[..], None).unwrap_or_else(|e| panic!("{what}: {e}"));
                assert_eq!(imported.root, root, "{what}");
            } else {
                let why = refused(&file, None);
                assert!(
                    why.starts_with("the root's path \"/éé")
                        && why.ends_with(
                            "takes 4098 bytes, more than 4096, the longest a saved scan reads"
                        ),
                    "{what}: {why}"
                );
            }
        }
        // As the caller checks the root once it is absolute.
        assert_eq!(super::check_root(&root).is_ok(), len == 4096);
    }
}

/// Past 4 KiB, the longest string ncdu's and gdu's reader keeps (the
/// root's limit; a name's is less), a name or the root is read to its end
/// and refused as at the limits themselves: what it is, how many bytes it
/// takes, its escapes decoded, and the limit that applies. Any other
/// string the reader keeps, a key, `progname` or `excluded`, is held to the
/// same 4 KiB.
#[test]
fn p5_sec_16_a_name_or_root_past_4_kib_is_refused_with_its_length() {
    // "€", a quote and "😀", escaped: 8 bytes, from 20 of the file.
    let escaped = r#"\u20ac\"\ud83d\ude00"#;
    let mib = 1 << 20;
    for progname in ["ncdu", "gdu"] {
        for (name, len) in [
            ("n".repeat(4096), 4096),
            ("n".repeat(4097), 4097),
            ("n".repeat(mib + 1), mib + 1),
            (escaped.repeat(1000), 8000),
        ] {
            for kind in KINDS {
                let what = format!("{progname} {kind} {len}");
                let file = ncdu_with(progname, b"/srv/imported", kind, name.as_bytes());
                let why = refused(&file, None);
                assert!(
                    why.starts_with("the name \"")
                        && why.ends_with(&format!(
                            "takes {len} bytes, more than 1024, the longest a saved scan reads"
                        )),
                    "{what}: {why}"
                );
            }
        }
        for (root, len) in [
            (long_path(4097), 4097),
            (long_path(mib + 2), mib + 2),
            (format!("/{}", escaped.repeat(1000)).into_bytes(), 8001),
        ] {
            let what = format!("{progname} root {len}");
            let why = refused(&ncdu_with(progname, &root, "file", b"x"), None);
            assert!(
                why.starts_with("the root's path \"/")
                    && why.ends_with(&format!(
                        "takes {len} bytes, more than 4096, the longest a saved scan reads"
                    )),
                "{what}: {why}"
            );
        }
    }
    for len in [4096, 4097] {
        let long = "p".repeat(len);
        for (what, file) in [
            ("progname", ncdu_with(&long, b"/srv/imported", "file", b"x")),
            (
                "a key",
                format!(r#"[1,2,{{"progname":"ncdu"}},[{{"name":"/srv/imported","{long}":1}}]]"#)
                    .into_bytes(),
            ),
            (
                "excluded",
                format!(
                    r#"[1,2,{{"progname":"ncdu"}},[{{"name":"/srv/imported"}},{{"name":"x","excluded":"{long}"}}]]"#
                )
                .into_bytes(),
            ),
        ] {
            if len == 4096 {
                import(&file[..], None).unwrap_or_else(|e| panic!("{what}: {e}"));
            } else {
                let why = refused(&file, None);
                assert!(
                    why.starts_with(
                        "a string takes 4097 bytes, more than 4096, the longest the import keeps, at byte "
                    ),
                    "{what}: {why}"
                );
            }
        }
    }
}

/// What an import accepts at both limits, a root of 4 KiB and a name of
/// 1 KiB as every kind of entry, saved as `import` saves it, reads back
/// whole: every row, every path, every directory's children and the
/// scan's errors, with no failed read and the layout kept.
#[test]
fn p5_sec_16_an_import_at_the_limits_reads_back_whole() {
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    use duscope_testkit::TestEnv;

    use crate::index::reader::Index;
    use crate::index::{IndexWriter, ScanId, ScanMeta, index_path};
    use crate::query::{self, TreeView};

    let env = TestEnv::new();
    let dir = env.tmp_dir();
    let root = long_path(4096);
    let name = vec![b'n'; 1024];
    let mut saved = 0;
    for kind in KINDS {
        for (format, file) in every_format(&root, kind, &name) {
            let what = format!("{} {kind}", format.as_str());
            let mut imported = import(&file[..], None).unwrap();
            let rollup = roll_up(&mut imported.arena);
            let id = ScanId::new(what.as_bytes(), 1, [0; 8]);
            let meta = ScanMeta {
                scan_id: id.clone(),
                root: imported.root.clone(),
                root_as_given: imported.root.clone(),
                started_at: 1,
                finished_at: 2,
                options: "{}".to_owned(),
                platform: "test".to_owned(),
                scanning_uid: 501,
                thread_count: 1,
                size_kind: "allocated",
                volume_total: 1 << 40,
                volume_free: 1 << 39,
                unaccounted_bytes: None,
                error_count: imported.entry_errors + imported.unreadable_dirs,
                vanished_count: 0,
                excluded_count: imported.excluded,
                clones_unavailable: false,
                incremental: false,
                parent_scan_id: None,
                source: format.source().to_owned(),
                tool_version: "0.0.0".to_owned(),
            };
            IndexWriter::write(&imported.arena, &rollup, &meta, &dir).unwrap();
            let index = Index::open(&index_path(&dir, &id)).unwrap();
            assert_eq!(
                index.root_path(),
                Path::new(std::ffi::OsStr::from_bytes(&root))
            );
            let mut found = false;
            for id in 0..index.len() {
                found |= *index.name(id) == name[..];
                let _ = index.path(id);
                let _ = index.child_dirs(id);
                let _ = query::children(&index, &index.node(id)).count();
            }
            let errors = index.scan_errors().unwrap();
            found |= errors.iter().any(|row| row.1.as_deref() == Some(&name[..]));
            assert!(found, "{what}: the name is not in the saved scan");
            assert!(index.failure().is_none(), "{what}: {:?}", index.failure());
            crate::check::rows_keep_the_layout(&index).unwrap();
            saved += 1;
        }
    }
    assert_eq!(saved, 15);
}

/// The formats an import reads, each in its own file.
const FORMATS: [ImportFormat; 3] = [ImportFormat::Ncdu, ImportFormat::Gdu, ImportFormat::Gpscan];

/// `format`'s file of the tree `/srv/t` whose entries below the root are
/// `body`, written in that format.
fn tree_of(format: ImportFormat, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 512);
    if format == ImportFormat::Gpscan {
        out.extend_from_slice(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<GrandPerspectiveScanDump appVersion="3.8.1" formatVersion="7">
<ScanInfo volumePath="/srv" scanTime="2027-01-15T08:00:00Z" fileSizeMeasure="physical">
<Folder name="t">"#,
        );
        out.extend_from_slice(body);
        out.extend_from_slice(b"</Folder>\n</ScanInfo>\n</GrandPerspectiveScanDump>\n");
    } else {
        out.extend_from_slice(
            format!(
                r#"[1,2,{{"progname":"{}","timestamp":1800000000}},
[{{"name":"/srv/t"}}"#,
                format.as_str()
            )
            .as_bytes(),
        );
        out.extend_from_slice(body);
        out.extend_from_slice(b"]]\n");
    }
    out
}

/// `format`'s file of a chain: `depth` directories below the root, each in
/// the one before, the last `depth` levels down holding `leaf`: a `file`,
/// a `dir` with nothing in it, and in ncdu's and gdu's formats a directory
/// written as an object (`dir object`) or one the tool did not enter
/// (`skipped`).
fn chain(format: ImportFormat, depth: usize, leaf: &str) -> Vec<u8> {
    let mut body = Vec::with_capacity(depth * 26 + 64);
    if format == ImportFormat::Gpscan {
        for _ in 0..depth {
            body.extend_from_slice(br#"<Folder name="d">"#);
        }
        body.extend_from_slice(match leaf {
            "file" => br#"<File name="leaf" size="1"/>"#,
            "dir" => br#"<Folder name="leaf"/>"#,
            _ => unreachable!("{leaf}"),
        });
        for _ in 0..depth {
            body.extend_from_slice(b"</Folder>");
        }
    } else {
        for _ in 0..depth {
            body.extend_from_slice(br#",[{"name":"d"}"#);
        }
        body.extend_from_slice(match leaf {
            "file" => br#",{"name":"leaf","asize":1}"#,
            "dir" => br#",[{"name":"leaf"}]"#,
            "dir object" => br#",{"name":"leaf","mode":16877}"#,
            "skipped" => br#",{"name":"leaf","excluded":"otherfs"}"#,
            _ => unreachable!("{leaf}"),
        });
        body.extend(std::iter::repeat_n(b']', depth));
    }
    tree_of(format, &body)
}

/// The leaves [`chain`] writes in `format` that are directories.
fn dir_leaves(format: ImportFormat) -> &'static [&'static str] {
    if format == ImportFormat::Gpscan {
        &["dir"]
    } else {
        &["dir", "dir object", "skipped"]
    }
}

/// `format`'s file of a root holding `files` files and, in ncdu's and
/// gdu's formats, `errors` entries the tool could not read (in a
/// `.gpscan`, which has none, more files): `files + errors + 1` entries.
fn flat(format: ImportFormat, files: usize, errors: usize) -> Vec<u8> {
    let mut body = Vec::with_capacity((files + errors) * 40);
    for i in 0..files + errors {
        let entry = match format {
            ImportFormat::Gpscan => format!(r#"<File name="f{i:x}" size="1"/>"#),
            _ if i < files => format!(r#",{{"name":"f{i:x}","asize":1}}"#),
            _ => format!(r#",{{"name":"f{i:x}","read_error":true}}"#),
        };
        body.extend_from_slice(entry.as_bytes());
    }
    tree_of(format, &body)
}

/// `input`'s refusal through a cap of `cap` bytes.
fn refused_capped(input: &[u8], cap: u64) -> String {
    match import_capped(input, None, cap) {
        Err(CoreError::ImportInvalid(why)) => why,
        Err(other) => panic!("not ImportInvalid: {other:?}"),
        Ok(imported) => panic!("imported {} entries", imported.arena.len()),
    }
}

/// What a refusal for the entries says, at a cap of `cap` bytes.
fn too_many(cap: u64) -> String {
    format!(
        "the tree holds more than {} entries, the most a gzipped file may hold: one for each 128 bytes of the {cap} it may decompress to; a file not gzipped has no such limit",
        cap / 128
    )
}

/// What a refusal for the depth says, at a cap of `cap` bytes.
fn too_deep(cap: u64) -> String {
    format!(
        "a directory lies more than {} levels below the root, the deepest a gzipped file may nest: a level for each 262144 bytes of the {cap} it may decompress to; a file not gzipped has no such limit",
        cap >> 18
    )
}

/// A gzipped file holds at most one entry for each 128 bytes of the cap it
/// is read through, 8,388,608 at the cap: the root, every directory and
/// file, and every entry the tool could not read count; one past it is
/// refused as it is read, in every format. The limit moves with the cap,
/// and a file not gzipped has none.
#[test]
fn p5_sec_17_a_gzipped_tree_holds_one_entry_for_each_128_bytes_of_the_cap() {
    assert_eq!((ENTRY_BYTES, ENTRIES_MAX), (128, 8_388_608));
    for cap in [1 << 20, 1 << 22] {
        let limit = usize::try_from(cap / ENTRY_BYTES).unwrap();
        for format in FORMATS {
            for errors in [0, 2] {
                let at = gzip(&flat(format, limit - 1 - errors, errors));
                let imported = import_capped(&at[..], None, cap).unwrap();
                let held = imported.arena.len() + imported.arena.errors().len();
                assert_eq!(held, limit, "{format:?}");
                let past = gzip(&flat(format, limit - errors, errors));
                assert_eq!(refused_capped(&past, cap), too_many(cap), "{format:?}");
            }
            // Not gzipped, the same tree imports whole.
            let plain = flat(format, limit + 10, 0);
            assert_eq!(
                import_capped(&plain[..], None, cap).unwrap().arena.len(),
                limit + 11
            );
        }
    }
    // An entry an exclude pattern left out is counted, not held, and so
    // not counted against the limit.
    let cap = 1 << 20;
    let limit = usize::try_from(cap / ENTRY_BYTES).unwrap();
    let mut body = Vec::new();
    for i in 0..limit - 1 {
        body.extend_from_slice(format!(r#",{{"name":"f{i:x}"}}"#).as_bytes());
    }
    for i in 0..100 {
        body.extend_from_slice(format!(r#",{{"name":"x{i}","excluded":"pattern"}}"#).as_bytes());
    }
    let file = gzip(&tree_of(ImportFormat::Ncdu, &body));
    let imported = import_capped(&file[..], None, cap).unwrap();
    assert_eq!((imported.arena.len(), imported.excluded), (limit, 100));
}

/// A gzipped file's directories lie at most one level below the root for
/// each 256 KiB of the cap, 4,096 at the cap, as the index's `depth`
/// counts them: a file in the deepest imports, and a directory below it,
/// opened or written as a leaf, is refused, in every format. The limit
/// moves with the cap, and a file not gzipped has none.
#[test]
fn p5_sec_17_a_gzipped_tree_nests_4096_levels_below_its_root_and_no_more() {
    assert_eq!((LEVEL_BYTES, DEPTH_MAX), (1 << 18, 4096));
    for (cap, depth) in [(DECOMPRESSED_CAP, 4096), (1 << 20, 4), (1 << 21, 8)] {
        assert_eq!(cap / LEVEL_BYTES, depth as u64);
        for format in FORMATS {
            let at = gzip(&chain(format, depth, "file"));
            let mut imported = import_capped(&at[..], None, cap).unwrap();
            assert_eq!(totals(&mut imported).3 as usize, depth, "{format:?}");
            let deepest = imported
                .arena
                .dir(DirId::new(u32::try_from(depth).unwrap()));
            assert_eq!(usize::from(deepest.depth), depth, "{format:?}");
            for leaf in dir_leaves(format) {
                let past = gzip(&chain(format, depth, leaf));
                assert_eq!(
                    refused_capped(&past, cap),
                    too_deep(cap),
                    "{format:?} {leaf}"
                );
            }
            let past = gzip(&chain(format, depth + 1, "file"));
            assert_eq!(refused_capped(&past, cap), too_deep(cap), "{format:?}");
            // Not gzipped, deeper still.
            let plain = chain(format, depth + 10, "dir");
            assert_eq!(
                import_capped(&plain[..], None, cap)
                    .unwrap()
                    .arena
                    .dir_count(),
                depth + 12
            );
        }
    }
}

/// A chain of directories as the 2 MB file that held 15 GiB writes it,
/// `,[{"name":"a"}` for each level and as long as the cap allows, but
/// sized for a test: within a cap of 1 MiB, then 200,000 levels at the
/// cap, then as a `.gpscan`. Each is refused at the depth limit, though
/// it decompresses within the cap.
#[test]
fn p5_sec_17_a_chain_like_the_2_mb_gzip_is_refused_within_the_cap() {
    let head = br#"[1,2,{"progname":"ncdu","progver":"2.4","timestamp":1766400000},[{"name":"/r"}"#;
    let unit = br#",[{"name":"a"}"#;
    let cap: u64 = 1 << 20;
    // head + root + (levels - 1) units + levels + 1 closing brackets.
    let levels = (usize::try_from(cap).unwrap() - head.len() - 1 + unit.len()) / (unit.len() + 1);
    let mut json = head.to_vec();
    for _ in 1..levels {
        json.extend_from_slice(unit);
    }
    json.extend(std::iter::repeat_n(b']', levels + 1));
    assert!(json.len() as u64 <= cap && json.len() as u64 > cap - 16);
    let mut gz = GzEncoder::new(Vec::new(), Compression::best());
    gz.write_all(&json).unwrap();
    let gz = gz.finish().unwrap();
    assert!(gz.len() < json.len() / 100, "{} bytes of gzip", gz.len());
    assert_eq!(refused_capped(&gz, cap), too_deep(cap));
    // 200,000 levels at the cap.
    let mut json = head.to_vec();
    for _ in 1..200_000 {
        json.extend_from_slice(unit);
    }
    json.extend(std::iter::repeat_n(b']', 200_001));
    assert_eq!(
        refused_capped(&gzip(&json), DECOMPRESSED_CAP),
        too_deep(DECOMPRESSED_CAP)
    );
    // A `.gpscan` of `<Folder name="a">` for each level.
    let deep = chain(ImportFormat::Gpscan, 200_000, "file");
    assert_eq!(
        refused_capped(&gzip(&deep), DECOMPRESSED_CAP),
        too_deep(DECOMPRESSED_CAP)
    );
}

/// Names are checked for one that comes twice in a directory when it
/// closes: among files, directories and entries the tool could not read,
/// with a directory's own entries between, at any depth; a name in two
/// directories is no repeat, nor are two names whose hashes are equal.
#[test]
fn p5_sec_17_a_name_twice_in_a_directory_is_found_at_its_close() {
    let ncdu = |body: &str| tree_of(ImportFormat::Ncdu, body.as_bytes());
    let twice: &[(&str, &str)] = &[
        (
            r#",{"name":"x"},[{"name":"s"},{"name":"y"}],{"name":"x"}"#,
            "x",
        ),
        (r#",[{"name":"s"},{"name":"y"},{"name":"y"}]"#, "y"),
        (r#",[{"name":"s"}],[{"name":"s"}]"#, "s"),
        (r#",{"name":"x"},[{"name":"x"}]"#, "x"),
        (r#",{"name":"x"},{"name":"x","excluded":"otherfs"}"#, "x"),
        (r#",{"name":"x"},{"name":"x","read_error":true}"#, "x"),
        (
            r#",{"name":"e","read_error":true},{"name":"e","read_error":true}"#,
            "e",
        ),
        (
            r#",[{"name":"a"},[{"name":"b"},{"name":"z"},{"name":"q"},{"name":"z"}]]"#,
            "z",
        ),
    ];
    for (body, name) in twice {
        let file = ncdu(body);
        let want = format!("the name \"{name}\" comes twice in one directory");
        assert_eq!(refused(&file, None), want, "{body}");
        assert_eq!(refused(&gzip(&file), None), want, "{body}");
    }
    let once = [
        r#",{"name":"x"},[{"name":"s"},{"name":"x"},[{"name":"t"},{"name":"x"}]],{"name":"y"}"#,
        r#",[{"name":"a"},{"name":"x"}],[{"name":"b"},{"name":"x"}],{"name":"x"}"#,
        r#",{"name":"x"},{"name":"x.","read_error":true},{"name":"x","excluded":"pattern"}"#,
    ];
    for body in once {
        import(&ncdu(body)[..], None).unwrap();
    }
    let gpscan = tree_of(
        ImportFormat::Gpscan,
        br#"<File name="x" size="1"/><Folder name="s"><File name="x" size="1"/></Folder><Folder name="x"/>"#,
    );
    assert_eq!(
        refused(&gzip(&gpscan), None),
        "the name \"x\" comes twice in one directory"
    );
    // Two names of one hash are told apart by their bytes.
    let mut seen = std::collections::HashMap::new();
    let (a, b) = (0u32..)
        .find_map(|i| {
            let name = format!("n{i}");
            let other = seen.insert(super::name_hash(name.as_bytes()), name.clone())?;
            Some((other, name))
        })
        .unwrap();
    assert_ne!(a, b);
    let pair = format!(r#",{{"name":"{a}"}},{{"name":"z"}},{{"name":"{b}"}}"#);
    assert_eq!(import(&ncdu(&pair)[..], None).unwrap().arena.len(), 4);
    let again = format!(r#"{pair},{{"name":"{a}"}}"#);
    assert_eq!(
        refused(&ncdu(&again), None),
        format!("the name \"{a}\" comes twice in one directory")
    );
    // One directory of 100,000 names, the last a repeat.
    let mut body = String::new();
    for i in 0..100_000 {
        body.push_str(r#",{"name":""#);
        body.push_str(&i.to_string());
        body.push_str(r#""}"#);
    }
    import(&ncdu(&body)[..], None).unwrap();
    body.push_str(r#",{"name":"31337"}"#);
    assert_eq!(
        refused(&ncdu(&body), None),
        "the name \"31337\" comes twice in one directory"
    );
}

/// What the import keeps for the open directories: 24 bytes for each, and
/// 8 for each of their entries so far, which go when their directory
/// closes; a chain keeps one entry for each level open.
#[test]
fn p5_sec_17_an_open_directory_keeps_8_bytes_for_each_entry_until_it_closes() {
    use super::{Builder, Item, Limits, Open, Sibling};

    assert_eq!((size_of::<Open>(), size_of::<Sibling>()), (24, 8));
    let item = |name: String, kind| Item::new(name.into_bytes(), kind);
    let mut tree = Builder::new(Limits::NONE);
    tree.open(&item("/r".to_owned(), Kind::Dir)).unwrap();
    for i in 0..1000 {
        tree.leaf(&item(format!("f{i}"), Kind::File)).unwrap();
    }
    tree.open(&item("sub".to_owned(), Kind::Dir)).unwrap();
    for i in 0..10 {
        tree.leaf(&item(format!("f{i}"), Kind::File)).unwrap();
    }
    assert_eq!(tree.siblings.len(), 1011);
    tree.close().unwrap();
    assert_eq!(tree.siblings.len(), 1001);
    tree.close().unwrap();
    assert!(tree.siblings.is_empty());
    let mut tree = Builder::new(Limits::NONE);
    tree.open(&item("/r".to_owned(), Kind::Dir)).unwrap();
    for _ in 0..5000 {
        tree.open(&item("d".to_owned(), Kind::Dir)).unwrap();
    }
    assert_eq!((tree.depth(), tree.siblings.len()), (5001, 5000));
    for _ in 0..=5000 {
        tree.close().unwrap();
    }
    assert!(tree.siblings.is_empty());
    assert_eq!(
        tree.finish(ImportFormat::Ncdu, None, None)
            .unwrap()
            .arena
            .len(),
        5001
    );
}

/// In a `.gpscan`, an element the reader passes over nests at most 4,096
/// deep, whatever the file, as a skipped JSON value does: the XML reader
/// keeps the name of every element open. The file's
/// `GrandPerspectiveScanDump` and its `ScanInfo` come once each.
#[test]
fn p5_sec_17_a_gpscan_element_passed_over_nests_at_most_4096_deep() {
    let nested = |depth: usize| {
        let mut body = Vec::new();
        for _ in 0..depth {
            body.extend_from_slice(b"<x>");
        }
        for _ in 0..depth {
            body.extend_from_slice(b"</x>");
        }
        tree_of(ImportFormat::Gpscan, &body)
    };
    import(&nested(4096)[..], None).unwrap();
    import(&gzip(&nested(4096))[..], None).unwrap();
    assert_eq!(refused(&nested(4097), None), "an element nests too deep");
    assert_eq!(
        refused(&gzip(&nested(100_000)), None),
        "an element nests too deep"
    );
    let head = r#"<GrandPerspectiveScanDump appVersion="3.8.1" formatVersion="7">"#;
    let info = r#"<ScanInfo volumePath="/srv" fileSizeMeasure="physical">"#;
    let cases = [
        (
            format!(
                "{head}{head}{info}<Folder name=\"t\"/></ScanInfo></GrandPerspectiveScanDump></GrandPerspectiveScanDump>"
            ),
            "the file holds a second GrandPerspectiveScanDump",
        ),
        (
            format!(
                "{head}{info}{info}<Folder name=\"t\"/></ScanInfo></ScanInfo></GrandPerspectiveScanDump>"
            ),
            "the file holds a second ScanInfo",
        ),
        (
            format!(
                "{head}{info}<Folder name=\"t\">{info}</ScanInfo></Folder></ScanInfo></GrandPerspectiveScanDump>"
            ),
            "the file holds a second ScanInfo",
        ),
    ];
    for (file, why) in cases {
        assert_eq!(refused(file.as_bytes(), None), why, "{file}");
    }
}

/// In a `.gpscan`, one event the XML reader reads, which it holds whole,
/// takes at most 2 MiB, whatever the file: a tag with its attributes, the
/// `>` within an attribute's value counted; a comment, the `<` within it
/// counted; and a text, with the `<` that ends it.
#[test]
fn p5_sec_17_a_gpscan_event_takes_at_most_2_mib() {
    const MAX: usize = 1 << 21;
    let within = |body: Vec<u8>| tree_of(ImportFormat::Gpscan, &body);
    let tag = |len: usize, fill: u8| {
        let mut tag = br#"<x a=""#.to_vec();
        tag.resize(len - 3, fill);
        tag.extend_from_slice(br#""/>"#);
        assert_eq!(tag.len(), len);
        tag
    };
    let comment = |len: usize| {
        let mut comment = b"<!--".to_vec();
        comment.resize(len - 3, b'<');
        comment.extend_from_slice(b"-->");
        comment
    };
    let text = |len: usize| vec![b' '; len];
    let why = "an element, or a text between elements, takes more than 2097152 bytes";
    for (case, at, past) in [
        ("a tag", tag(MAX, b'a'), tag(MAX + 1, b'a')),
        ("a tag of >", tag(MAX, b'>'), tag(MAX + 1, b'>')),
        ("a comment", comment(MAX), comment(MAX + 1)),
        ("a text", text(MAX - 1), text(MAX)),
    ] {
        let at = within(at);
        import(&at[..], None).unwrap_or_else(|e| panic!("{case}: {e:?}"));
        import(&gzip(&at)[..], None).unwrap_or_else(|e| panic!("{case}: {e:?}"));
        let past = within(past);
        assert_eq!(refused(&past, None), why, "{case}");
        assert_eq!(refused(&gzip(&past), None), why, "{case}");
    }
    // An attribute of 100 MB, gzipped, is refused at its first 2 MiB.
    let mut big = br#"<File name=""#.to_vec();
    big.resize(100_000_000, b'a');
    big.extend_from_slice(br#"" size="1"/>"#);
    assert_eq!(refused(&gzip(&within(big)), None), why);
}

/// A name or root that is a run of lone surrogate escapes, 100,000 of them
/// (U+FFFD each, 300,000 bytes), is refused with its length, from ncdu's
/// and gdu's files, gzipped or not, as a longer name of other characters is.
#[test]
fn p5_sec_17_a_name_of_lone_surrogates_is_refused_with_its_length() {
    let run = r"\ud800".repeat(100_000);
    for progname in ["ncdu", "gdu"] {
        for kind in KINDS {
            let file = ncdu_with(progname, b"/srv/imported", kind, run.as_bytes());
            for (packed, input) in [("plain", file.clone()), ("gzipped", gzip(&file))] {
                let why = refused(&input, None);
                assert!(
                    why.starts_with("the name \"\u{fffd}")
                        && why.ends_with(
                            "takes 300000 bytes, more than 1024, the longest a saved scan reads"
                        ),
                    "{progname} {kind} {packed}: {why}"
                );
            }
        }
        let root = format!("/{run}");
        let why = refused(&ncdu_with(progname, root.as_bytes(), "file", b"x"), None);
        assert!(
            why.starts_with("the root's path \"/\u{fffd}")
                && why.ends_with(
                    "takes 300001 bytes, more than 4096, the longest a saved scan reads"
                ),
            "{progname} root: {why}"
        );
    }
}

/// `input`'s refusal as a stream through a cap of `cap` bytes.
fn refused_streamed(input: &[u8], cap: u64) -> String {
    match import_within(input, None, cap, Origin::Stream) {
        Err(CoreError::ImportInvalid(why)) => why,
        Err(other) => panic!("not ImportInvalid: {other:?}"),
        Ok(imported) => panic!("imported {} entries", imported.arena.len()),
    }
}

/// A stream not gzipped, a pipe above all, has no size to hold the tree it
/// describes, so it is held to the cap and the limits a gzipped file is:
/// one entry for each 128 bytes of the cap and a level for each 256 KiB,
/// in every format, and no more than the cap read; its refusals name a
/// pipe. A gzipped stream is held as a gzipped file is, and a regular file
/// not gzipped is not held at all.
#[test]
fn p5_sec_17_a_stream_not_gzipped_is_held_to_the_cap_and_the_limits_of_a_gzipped_file() {
    let tail = "a file not gzipped has no such limit";
    for cap in [1 << 20, 1 << 22] {
        let limit = usize::try_from(cap / ENTRY_BYTES).unwrap();
        let piped = format!(
            "the tree holds more than {limit} entries, the most a pipe may hold: one for each 128 bytes of the {cap} read from it; {tail}"
        );
        for format in FORMATS {
            let at = flat(format, limit - 3, 2);
            let imported = import_within(&at[..], None, cap, Origin::Stream).unwrap();
            assert_eq!(imported.arena.len() + imported.arena.errors().len(), limit);
            let past = flat(format, limit - 2, 2);
            assert_eq!(refused_streamed(&past, cap), piped, "{format:?}");
            // As a regular file, the same tree imports whole.
            import_within(&past[..], None, cap, Origin::File).unwrap();
            // Gzipped, a stream is a gzipped file.
            assert_eq!(refused_streamed(&gzip(&past), cap), too_many(cap));
        }
    }
    for (cap, depth) in [(DECOMPRESSED_CAP, 4096), (1 << 20, 4)] {
        let too_deep = format!(
            "a directory lies more than {depth} levels below the root, the deepest a pipe may nest: a level for each 262144 bytes of the {cap} read from it; {tail}"
        );
        for format in FORMATS {
            let at = chain(format, depth, "file");
            let mut imported = import_within(&at[..], None, cap, Origin::Stream).unwrap();
            assert_eq!(totals(&mut imported).3 as usize, depth, "{format:?}");
            let past = chain(format, depth + 1, "file");
            assert_eq!(refused_streamed(&past, cap), too_deep, "{format:?}");
            import_within(&past[..], None, cap, Origin::File).unwrap();
        }
    }
    // Past the cap, whatever it holds; a file of the same bytes is read.
    let cap = 1 << 16;
    let mut padded = tree_of(ImportFormat::Ncdu, br#",{"name":"x"}"#);
    padded.resize(usize::try_from(cap).unwrap() + 1, b' ');
    assert_eq!(
        refused_streamed(&padded, cap),
        format!("the pipe gives more than {cap} bytes, the most an import reads from one; {tail}")
    );
    padded.truncate(usize::try_from(cap).unwrap());
    import_within(&padded[..], None, cap, Origin::Stream).unwrap();
    padded.resize(usize::try_from(cap).unwrap() * 2, b' ');
    import_within(&padded[..], None, cap, Origin::File).unwrap();
    // At the cap, through `import_from`.
    let past = chain(ImportFormat::Ncdu, 4097, "file");
    assert!(matches!(
        super::import_from(&past[..], None, Origin::Stream),
        Err(CoreError::ImportInvalid(_))
    ));
    import(&past[..], None).unwrap();
}

/// A refusal for a limit of a gzipped file or a pipe (the cap, the
/// entries, the depth) is told from every other, which a file not gzipped
/// would not lift: its words say so, and `past_limits` reads them.
#[test]
fn p5_sec_17_a_refusal_for_a_limit_is_told_from_one_for_the_file() {
    use super::past_limits;

    let cap = 1 << 20;
    let limit = usize::try_from(cap / ENTRY_BYTES).unwrap();
    let mut padded = tree_of(ImportFormat::Ncdu, b"");
    padded.resize(usize::try_from(cap).unwrap() + 1, b' ');
    let limits = [
        refused_capped(&gzip(&flat(ImportFormat::Ncdu, limit, 0)), cap),
        refused_capped(&gzip(&chain(ImportFormat::Gpscan, 5, "file")), cap),
        refused_capped(&gzip(&padded), cap),
        refused_streamed(&flat(ImportFormat::Gdu, limit, 0), cap),
        refused_streamed(&chain(ImportFormat::Ncdu, 5, "file"), cap),
        refused_streamed(&padded, cap),
    ];
    for why in &limits {
        assert!(past_limits(why), "{why}");
    }
    let mut long = br#"<File name=""#.to_vec();
    long.resize(3 << 20, b'a');
    long.extend_from_slice(br#"" size="1"/>"#);
    let others = [
        refused(b"no tree", None),
        refused(
            &tree_of(ImportFormat::Ncdu, br#",{"name":"x"},{"name":"x"}"#),
            None,
        ),
        refused(
            &gzip(&tree_of(ImportFormat::Ncdu, br#",{"name":"a/b"}"#)),
            None,
        ),
        refused(&tree_of(ImportFormat::Gpscan, &long), None),
        refused_streamed(&tree_of(ImportFormat::Gpscan, b"<Folder>"), cap),
        refused_streamed(b"[1,2,{}", cap),
    ];
    for why in &others {
        assert!(!past_limits(why), "{why}");
    }
}

/// In a `.gpscan`, an element's name takes at most 256 bytes, whatever the
/// file: the XML reader keeps the name of each element open, so 4,096
/// elements passed over hold 1 MiB of names at most. A longer name is
/// refused as its tag is read, opened or empty, passed over or not, where
/// names of up to an event each had let a 1 MB gzip hold 1 GiB.
#[test]
fn p5_sec_17_a_gpscan_element_name_takes_at_most_256_bytes() {
    let name = |len: usize| "n".repeat(len);
    let within = |body: String| tree_of(ImportFormat::Gpscan, body.as_bytes());
    let why = |len: usize| format!("an element's name takes {len} bytes, more than 256");
    for len in [256, 257, 2_000_000] {
        let n = name(len);
        let cases = [
            format!("<{n}></{n}>"),
            format!("<{n}/>"),
            format!(r#"<File name="x" size="1"><{n}></{n}></File>"#),
            format!("<a><b><{n}/></b></a>"),
        ];
        for body in cases {
            let file = within(body);
            if len == 256 {
                import(&file[..], None).unwrap();
            } else {
                assert_eq!(refused(&file, None), why(len));
                assert_eq!(refused(&gzip(&file), None), why(len));
            }
        }
    }
    // Before the scan dump, as within it.
    let before = format!(
        "<{}/>{}",
        name(300),
        String::from_utf8(within(String::new())).unwrap()
    );
    assert_eq!(refused(before.as_bytes(), None), why(300));
    // 4,096 elements passed over, each named 256 bytes, read; one more
    // byte in the deepest's name is refused, gzipped or not.
    let nested = |last: usize| {
        let mut body = String::new();
        for depth in 0..4096 {
            let len = if depth == 4095 { last } else { 256 };
            body.push('<');
            body.push_str(&name(len));
            body.push('>');
        }
        for depth in (0..4096).rev() {
            let len = if depth == 4095 { last } else { 256 };
            body.push_str("</");
            body.push_str(&name(len));
            body.push('>');
        }
        within(body)
    };
    import(&gzip(&nested(256))[..], None).unwrap();
    assert_eq!(refused(&nested(257), None), why(257));
    assert_eq!(refused(&gzip(&nested(257)), None), why(257));
}

/// An element's name with a prefix (`p:name`) is counted whole, prefix and
/// all, as the XML reader keeps it: 256 bytes import and 257 are refused,
/// whether the local name or the prefix makes them long, opened or empty,
/// passed over or not, gzipped or not; a prefix of 2 MB to a name of one
/// byte is refused as its tag is read.
#[test]
fn p5_sec_17_a_gpscan_element_name_with_a_prefix_takes_at_most_256_bytes() {
    let within = |body: String| tree_of(ImportFormat::Gpscan, body.as_bytes());
    let why = |len: usize| format!("an element's name takes {len} bytes, more than 256");
    for len in [256, 257] {
        let long_name = format!("p:{}", "n".repeat(len - 2));
        let long_prefix = format!("{}:x", "p".repeat(len - 2));
        for n in [long_name, long_prefix] {
            assert_eq!(n.len(), len);
            let cases = [
                format!("<{n}></{n}>"),
                format!("<{n}/>"),
                format!(r#"<File name="x" size="1"><{n}></{n}></File>"#),
                format!("<a><b><{n}/></b></a>"),
            ];
            for body in cases {
                let file = within(body);
                if len == 256 {
                    import(&file[..], None).unwrap();
                } else {
                    assert_eq!(refused(&file, None), why(len), "{n}");
                    assert_eq!(refused(&gzip(&file), None), why(len), "{n}");
                }
            }
        }
    }
    let n = format!("{}:x", "p".repeat(2_000_000));
    let file = within(format!("<a><{n}></{n}></a>"));
    assert_eq!(refused(&file, None), why(2_000_002));
    assert_eq!(refused(&gzip(&file), None), why(2_000_002));
}

/// ncdu 1.19's export of a tree as `ncdu -0 -o FILE` writes it, its
/// default, which holds no `uid`, `gid`, `mode` or `mtime`; its root
/// renamed.
const NCDU_DEFAULT: &[u8] = br#"[1,2,{"progname":"ncdu","progver":"1.19","timestamp":1798004502},
[{"name":"/srv/tree","asize":4096,"dsize":4096,"dev":2049},
{"name":"today.bin","asize":3000000,"dsize":3002368},
{"name":"yesterday.log","asize":2000000,"dsize":2002944},
[{"name":"sub","asize":4096,"dsize":4096},
{"name":"fresh.dat","asize":1000000,"dsize":1003520},
{"name":"old-2019.iso","asize":1500000,"dsize":1503232}]]]
"#;

/// The same tree as `ncdu -0 -e -o FILE` writes it.
const NCDU_EXTENDED: &[u8] = br#"[1,2,{"progname":"ncdu","progver":"1.19","timestamp":1798004502},
[{"name":"/srv/tree","asize":4096,"dsize":4096,"dev":2049,"uid":1000,"gid":1000,"mode":16893,"mtime":1798004502},
{"name":"today.bin","asize":3000000,"dsize":3002368,"uid":1000,"gid":1000,"mode":33204,"mtime":1798004502},
{"name":"yesterday.log","asize":2000000,"dsize":2002944,"uid":1000,"gid":1000,"mode":33204,"mtime":1797918102},
[{"name":"sub","asize":4096,"dsize":4096,"uid":1000,"gid":1000,"mode":16893,"mtime":1798004502},
{"name":"fresh.dat","asize":1000000,"dsize":1003520,"uid":1000,"gid":1000,"mode":33204,"mtime":1798004502},
{"name":"old-2019.iso","asize":1500000,"dsize":1503232,"uid":1000,"gid":1000,"mode":33204,"mtime":1551441600}]]]
"#;

/// [`NCDU_EXTENDED`] with entries an exclude pattern kept ncdu from
/// examining, which it writes without times in any export, and two links
/// of one inode as ncdu 1 marks them, `hlnkc` without a count.
fn ncdu_extended_with_links() -> Vec<u8> {
    let text = std::str::from_utf8(NCDU_EXTENDED).unwrap();
    text.replacen(
        r#"{"name":"today.bin""#,
        r#"{"name":"skipped.iso","excluded":"pattern"},
{"name":"cache","excluded":"pattern","mode":16877},
{"name":"one","asize":10,"dsize":4096,"ino":9,"hlnkc":true,"uid":0,"gid":0,"mode":33188,"mtime":1700000000},
{"name":"two","asize":10,"dsize":4096,"ino":9,"hlnkc":true,"uid":0,"gid":0,"mode":33188,"mtime":1700000000},
{"name":"counted","asize":10,"dsize":4096,"ino":8,"nlink":3,"uid":0,"gid":0,"mode":33188,"mtime":1700000000},
{"name":"today.bin""#,
        1,
    )
    .into_bytes()
}

/// The entry of `imported` named `name`.
fn entry_named(imported: &Imported, name: &[u8]) -> crate::arena::EntryIdx {
    (0..imported.arena.len())
        .map(|i| crate::arena::EntryIdx::from_raw(u32::try_from(i).unwrap()))
        .find(|&idx| imported.arena.entry(idx).name == name)
        .unwrap_or_else(|| panic!("no entry {}", String::from_utf8_lossy(name)))
}

/// ncdu's default export holds no times and no owners, and the import
/// says so, where it read each time as 1970; its `-e` export holds both,
/// and the import keeps them. No format holds a change time: every
/// entry's is unknown. An entry a pattern kept ncdu from examining has no
/// time in any export, and makes no tree one that holds none.
#[test]
fn p5_core_32a_ncdu_default_export_holds_no_times_and_says_so() {
    use crate::arena::CTIME_UNKNOWN;

    let default = import(NCDU_DEFAULT, None).unwrap();
    assert!(default.arena.times_absent());
    assert_eq!(default.arena.attrs(), duscope_walk::Attrs::Basic);
    for entry in default.arena.entries() {
        assert_eq!(entry.mtime_ns, 0, "{:?}", entry.name);
        assert_eq!(entry.ctime_ns, CTIME_UNKNOWN, "{:?}", entry.name);
    }
    for file in [NCDU_EXTENDED.to_vec(), ncdu_extended_with_links()] {
        let extended = import(&file[..], None).unwrap();
        assert!(!extended.arena.times_absent());
        assert_eq!(extended.arena.attrs(), duscope_walk::Attrs::Full);
        let old = entry_named(&extended, b"old-2019.iso");
        assert_eq!(
            extended.arena.entry(old).mtime_ns,
            1_551_441_600_000_000_000
        );
        assert_eq!(extended.arena.entry(old).ctime_ns, CTIME_UNKNOWN);
        let full = extended.arena.full(old).unwrap();
        assert_eq!((full.uid, full.gid, full.mode), (1000, 1000, 33204));
        let sub = extended.arena.full(entry_named(&extended, b"sub")).unwrap();
        assert_eq!(sub.mode, 16893);
    }
    // A .gpscan element without `modified` makes the tree one that holds
    // no times, as GPSCAN's empty folder does; with every one given, the
    // tree holds them.
    assert!(import(GPSCAN, None).unwrap().arena.times_absent());
    let dated = std::str::from_utf8(GPSCAN).unwrap().replace(
        r#"<Folder name="empty"/>"#,
        r#"<Folder name="empty" modified="2027-01-15T08:00:00Z"/>"#,
    );
    let dated = import(dated.as_bytes(), None).unwrap();
    assert!(!dated.arena.times_absent());
    assert_eq!(dated.arena.attrs(), duscope_walk::Attrs::Basic);
}

/// A link count the file does not give is not made up: two links ncdu 1
/// marks `hlnkc` alone count once, as a hard link's do, with no count;
/// one ncdu 2 gives (`nlink`) is kept.
#[test]
fn p5_core_32a_a_hard_link_without_its_count_has_none() {
    use crate::arena::NLINK_UNKNOWN;

    let mut imported = import(&ncdu_extended_with_links()[..], None).unwrap();
    for name in [&b"one"[..], b"two"] {
        let link = imported.arena.entry(entry_named(&imported, name));
        assert_eq!(link.nlink, NLINK_UNKNOWN, "{name:?}");
    }
    let counted = entry_named(&imported, b"counted");
    assert_eq!(imported.arena.entry(counted).nlink, 3);
    // `one` and `two` are one inode: its 10 bytes and 4,096 on disk count
    // once.
    let (apparent, allocated, files, _) = totals(&mut imported);
    assert_eq!(files, 7);
    assert_eq!(
        apparent,
        4096 * 2 + 10 + 10 + 3_000_000 + 2_000_000 + 1_000_000 + 1_500_000
    );
    assert_eq!(
        allocated,
        4096 * 2 + 4096 + 4096 + 3_002_368 + 2_002_944 + 1_003_520 + 1_503_232
    );
}

/// GrandPerspective's dump of the tally measure (the shape of its own
/// output: `size` 1 for each file), which counts files rather than bytes.
const GPSCAN_TALLY: &[u8] = br#"<?xml version="1.0" encoding="UTF-8"?>
<GrandPerspectiveScanDump appVersion="3.8.2" formatVersion="7">
<ScanInfo volumePath="/" volumeSize="994610155520" freeSpace="111553376256" scanTime="2026-12-22T10:00:00Z" fileSizeMeasure="tally">
<Folder name="Users/someone/Movies" created="2026-01-01T00:00:00Z" modified="2026-12-01T00:00:00Z" accessed="2026-12-22T00:00:00Z">
<File name="film-a.mov" size="1" created="2026-01-01T00:00:00Z" modified="2026-01-01T00:00:00Z" accessed="2026-12-01T00:00:00Z"/>
<File name="film-b.mov" size="1" created="2026-01-01T00:00:00Z" modified="2026-01-01T00:00:00Z" accessed="2026-12-01T00:00:00Z"/>
<Folder name="clips" created="2026-01-01T00:00:00Z" modified="2026-12-01T00:00:00Z" accessed="2026-12-22T00:00:00Z">
<File name="c1.mov" size="1" created="2026-01-01T00:00:00Z" modified="2026-01-01T00:00:00Z" accessed="2026-12-01T00:00:00Z"/>
</Folder>
</Folder>
</ScanInfo>
</GrandPerspectiveScanDump>
"#;

/// A `.gpscan` is read in the measure its `fileSizeMeasure` names,
/// physical where it names none, as GrandPerspective measures by default;
/// a tally is refused, and so is a measure it does not name. ncdu's export
/// holds both sizes.
#[test]
fn p5_core_32a_a_gpscan_is_read_in_the_measure_it_names() {
    use super::SizeMeasure;

    let with = |measure: &str| {
        std::str::from_utf8(GPSCAN)
            .unwrap()
            .replace(r#" fileSizeMeasure="physical""#, measure)
    };
    for (attribute, measure) in [
        (r#" fileSizeMeasure="physical""#, SizeMeasure::Allocated),
        (r#" fileSizeMeasure="logical""#, SizeMeasure::Apparent),
        ("", SizeMeasure::Allocated),
    ] {
        let file = with(attribute);
        let mut imported = import(file.as_bytes(), None).unwrap();
        assert_eq!(imported.size_measure, Some(measure), "{attribute:?}");
        // The one size stands for both.
        let (apparent, allocated, _, _) = totals(&mut imported);
        assert_eq!((apparent, allocated), (8192 + 4096, 8192 + 4096));
    }
    assert_eq!(SizeMeasure::Apparent.as_str(), "apparent");
    assert_eq!(SizeMeasure::Allocated.as_str(), "allocated");
    for file in [GPSCAN_TALLY.to_vec(), gzip(GPSCAN_TALLY)] {
        let why = refused(&file, None);
        assert!(
            why.starts_with("the .gpscan measures its files by tally")
                && why.contains("logical or the physical file size measure"),
            "{why}"
        );
    }
    let why = refused(with(r#" fileSizeMeasure="bogus""#).as_bytes(), None);
    assert_eq!(
        why,
        "the .gpscan's fileSizeMeasure \"bogus\" is none of logical, physical or tally"
    );
    assert_eq!(import(NCDU_DEFAULT, None).unwrap().size_measure, None);
}

/// `imported`, rolled up and saved under `dir` as `import:<format>` in
/// `size_kind`, as `import` saves it; the saved scan, and a connection to
/// its file.
fn saved(
    mut imported: Imported,
    dir: &std::path::Path,
    size_kind: &'static str,
) -> (crate::index::reader::Index, rusqlite::Connection) {
    use crate::index::reader::Index;
    use crate::index::{IndexWriter, ScanId, ScanMeta, index_path};

    let rollup = roll_up(&mut imported.arena);
    let id = ScanId::new(&imported.root, 1, [0; 8]);
    let meta = ScanMeta {
        scan_id: id.clone(),
        root: imported.root.clone(),
        root_as_given: imported.root.clone(),
        started_at: 1,
        finished_at: 2,
        options: "{}".to_owned(),
        platform: "test".to_owned(),
        scanning_uid: 501,
        thread_count: 1,
        size_kind,
        volume_total: 1 << 40,
        volume_free: 1 << 39,
        unaccounted_bytes: None,
        error_count: imported.entry_errors + imported.unreadable_dirs,
        vanished_count: 0,
        excluded_count: imported.excluded,
        clones_unavailable: false,
        incremental: false,
        parent_scan_id: None,
        source: imported.format.source().to_owned(),
        tool_version: "0.0.0".to_owned(),
    };
    IndexWriter::write(&imported.arena, &rollup, &meta, dir).unwrap();
    let file = index_path(dir, &id);
    (
        Index::open(&file).unwrap(),
        rusqlite::Connection::open(&file).unwrap(),
    )
}

/// The values of `sql`'s first column, as text (NULL as `None`).
fn column(db: &rusqlite::Connection, sql: &str) -> Vec<Option<String>> {
    db.prepare(sql)
        .unwrap()
        .query_map([], |row| {
            Ok(match row.get_ref(0)? {
                rusqlite::types::ValueRef::Null => None,
                rusqlite::types::ValueRef::Integer(n) => Some(n.to_string()),
                rusqlite::types::ValueRef::Text(t) => Some(String::from_utf8_lossy(t).into_owned()),
                other => Some(format!("{other:?}")),
            })
        })
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// A saved import stores what its file held and nothing it did not: no
/// change time, no access or creation time, no link count ncdu 1 left
/// out, the owners and modes of ncdu's `-e`, and the two facts of
/// `scan_meta`, which the reader reads back.
#[test]
fn p5_core_32a_a_saved_import_stores_what_its_file_held() {
    use duscope_testkit::TestEnv;

    use crate::query::TreeView;

    let env = TestEnv::new();
    let meta = |db: &rusqlite::Connection, key: &str| {
        column(
            db,
            &format!("SELECT value FROM scan_meta WHERE key = '{key}'"),
        )
    };
    // ncdu's -e export, with links ncdu 1 marks without their count.
    let extended = import(&ncdu_extended_with_links()[..], None).unwrap();
    let (index, db) = saved(extended, &env.tmp_dir().join("extended"), "allocated");
    assert_eq!(meta(&db, "times_absent"), [Some("0".to_owned())]);
    assert_eq!(meta(&db, "size_measure"), [None]);
    assert_eq!(meta(&db, "attrs"), [Some("basic".to_owned())]);
    for table in ["dirs", "files"] {
        let sql = format!(
            "SELECT COUNT(*) FROM {table} WHERE ctime IS NOT NULL OR atime IS NOT NULL OR btime IS NOT NULL"
        );
        assert_eq!(column(&db, &sql), [Some("0".to_owned())], "{table}");
        // But the directory a pattern kept ncdu out of, which it never
        // examined.
        let sql = format!(
            "SELECT COUNT(*) FROM {table} WHERE (mode IS NULL OR uid IS NULL OR gid IS NULL) \
             AND name != CAST('cache' AS BLOB)"
        );
        assert_eq!(column(&db, &sql), [Some("0".to_owned())], "{table}");
    }
    let nlink = |name: &str| {
        column(
            &db,
            &format!("SELECT nlink FROM files WHERE name = CAST('{name}' AS BLOB)"),
        )
    };
    assert_eq!(nlink("one"), [None]);
    assert_eq!(nlink("two"), [None]);
    assert_eq!(nlink("counted"), [Some("3".to_owned())]);
    assert_eq!(nlink("today.bin"), [Some("1".to_owned())]);
    // The inode's row holds the links the tree lists, at least 2: a lower
    // bound, never a count made up past it.
    assert_eq!(
        column(
            &db,
            "SELECT nlink || ' ' || seen FROM hardlinks ORDER BY ino"
        ),
        [Some("3 1".to_owned()), Some("2 2".to_owned())]
    );
    assert!(!index.times_absent() && !index.holds_ctimes() && index.holds_modes());
    assert_eq!(index.size_measure(), None);
    assert!(index.imported());
    let one = (0..index.len())
        .find(|&id| *index.name(id) == b"one"[..])
        .unwrap();
    let node = index.node(one);
    assert_eq!(
        (node.ctime(), node.links(), node.atime_ns),
        (None, None, None)
    );
    assert_eq!(node.mode, Some(33188));
    assert_eq!(index.node(0).ctime(), None);
    crate::check::rows_keep_the_layout(&index).unwrap();
    // ncdu's default export: no times, no owners.
    let default = import(NCDU_DEFAULT, None).unwrap();
    let (index, db) = saved(default, &env.tmp_dir().join("default"), "allocated");
    assert_eq!(meta(&db, "times_absent"), [Some("1".to_owned())]);
    assert!(index.times_absent() && !index.holds_modes());
    assert_eq!(
        column(
            &db,
            "SELECT COUNT(*) FROM files WHERE mode IS NOT NULL OR mtime != 0"
        ),
        [Some("0".to_owned())]
    );
    // A .gpscan of the logical measure, saved in it.
    let logical = std::str::from_utf8(GPSCAN).unwrap().replace(
        r#"fileSizeMeasure="physical""#,
        r#"fileSizeMeasure="logical""#,
    );
    let imported = import(logical.as_bytes(), None).unwrap();
    let kind = imported.size_measure.unwrap().as_str();
    let (index, db) = saved(imported, &env.tmp_dir().join("logical"), kind);
    assert_eq!(meta(&db, "size_measure"), [Some("apparent".to_owned())]);
    assert_eq!(meta(&db, "size_kind"), [Some("apparent".to_owned())]);
    assert_eq!(index.size_measure(), Some("apparent"));
    let (index, _) = saved(
        import(GPSCAN, None).unwrap(),
        &env.tmp_dir().join("physical"),
        "allocated",
    );
    assert_eq!(index.size_measure(), Some("allocated"));
}

/// A time past 2262, or before 1677, saturates to the ends of the
/// nanoseconds an `i64` holds, as the walk's does, rather than fail the
/// whole import: ncdu's `mtime` and `timestamp`, and a `.gpscan`'s
/// `modified` and `scanTime`. The tree holds its times.
#[test]
fn p5_core_26a_a_time_past_2262_imports_saturated() {
    // 2300-01-01 and 1600-01-01, in Unix seconds.
    let (late, early) = (10_413_792_000_i64, -11_676_096_000_i64);
    let ncdu = format!(
        r#"[1,2,{{"progname":"ncdu","progver":"1.19","timestamp":{late}}},
[{{"name":"/t","asize":0,"dsize":0,"mtime":{late}}},
{{"name":"late","asize":1,"dsize":4096,"mtime":{late}}},
{{"name":"early","asize":1,"dsize":4096,"mtime":{early}}},
{{"name":"now","asize":1,"dsize":4096,"mtime":1700000000}}]]"#
    );
    let gpscan = r#"<?xml version="1.0" encoding="UTF-8"?>
<GrandPerspectiveScanDump appVersion="3.8.1" formatVersion="7">
<ScanInfo volumePath="/" scanTime="2300-01-01T00:00:00Z" fileSizeMeasure="physical">
<Folder name="t" modified="2300-01-01T00:00:00Z">
<File name="late" size="4096" modified="2300-01-01T00:00:00Z"/>
<File name="early" size="4096" modified="1600-01-01T00:00:00Z"/>
<File name="now" size="4096" modified="2023-11-14T22:13:20Z"/>
</Folder>
</ScanInfo>
</GrandPerspectiveScanDump>
"#;
    for file in [ncdu.as_str(), gpscan] {
        let imported = import(file.as_bytes(), None).unwrap();
        assert_eq!(imported.scanned_at, Some(i64::MAX), "{file}");
        assert!(!imported.arena.times_absent());
        let mtime = |name: &[u8]| imported.arena.entry(entry_named(&imported, name)).mtime_ns;
        assert_eq!(
            (mtime(b"t"), mtime(b"late"), mtime(b"early"), mtime(b"now")),
            (i64::MAX, i64::MAX, i64::MIN, 1_700_000_000_000_000_000),
            "{file}"
        );
    }
}

/// A gzip member of `blocks` empty stored deflate blocks, five bytes each
/// that decompress to nothing, and no final block.
fn empty_blocks(blocks: usize) -> Vec<u8> {
    let mut gz = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
    for _ in 0..blocks {
        gz.extend_from_slice(&[0, 0, 0, 0xff, 0xff]);
    }
    gz
}

/// A gzipped stream is held to the cap in bytes read as well as in bytes
/// decompressed: endless empty deflate blocks, or empty gzip members,
/// which decompress to nothing, are refused at the cap with the pipe's
/// refusal, which ends in the limits' words. A regular file is bounded by
/// its size, and is read to its end.
#[test]
fn p5_core_26a_a_gzipped_stream_is_held_to_the_cap_in_bytes_read() {
    use super::past_limits;

    let cap = 1 << 16;
    let refusal = format!(
        "the pipe gives more than {cap} bytes, the most an import reads from one; a file not gzipped has no such limit"
    );
    let blocks = empty_blocks(usize::try_from(cap).unwrap() / 5 + 64);
    let members: Vec<u8> = gzip(b"").repeat(usize::try_from(cap).unwrap() / 16);
    for input in [&blocks, &members] {
        assert!(input.len() as u64 > cap);
        let why = refused_streamed(input, cap);
        assert_eq!(why, refusal);
        assert!(past_limits(&why));
        // As a regular file, it is read to its end, and refused for what
        // it holds.
        match import_within(&input[..], None, cap, Origin::File) {
            Err(CoreError::ImportInvalid(why)) => assert!(!past_limits(&why), "{why}"),
            other => panic!("{:?}", other.map(|_| ())),
        }
    }
    // Within the cap in both, a gzipped stream imports.
    let tree = gzip(&tree_of(ImportFormat::Ncdu, br#",{"name":"x"}"#));
    import_within(&tree[..], None, cap, Origin::Stream).unwrap();
}
