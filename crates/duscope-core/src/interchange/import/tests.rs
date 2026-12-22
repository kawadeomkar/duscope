use std::io::Write;

use duscope_walk::{DirId, Kind, Skip};
use flate2::Compression;
use flate2::write::GzEncoder;

use super::{CoreError, DECOMPRESSED_CAP, ImportFormat, Imported, import, import_capped};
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
