//! The file's side: every column of every table, read with plain SQL and
//! held to what the scan holds ([`Want`]) as `docs/index-format.md` lays it
//! out. The tables' columns are listed here in the schema's order, and the
//! file's must be exactly these: a column added to the schema fails the
//! round trip until this file says what it holds.

use std::collections::{BTreeMap, HashMap};

use duscope_walk::AtimeUpdates;
use rusqlite::Connection;
use rusqlite::types::Value;

use super::want::{Want, bits, ext, kind_text, reason_text};
use crate::arena::{EntryIdx, NLINK_UNKNOWN};

/// Every table, with its columns in the schema's order and the columns
/// that order its rows.
pub(super) const TABLES: [(&str, &[&str], &str); 9] = [
    ("scan_meta", &["key", "value"], "key"),
    (
        "scan_volumes",
        &[
            "dev",
            "mnt_id",
            "mount_point",
            "fs_type",
            "read_only",
            "entered",
            "reason",
            "case_sensitive",
            "normalization",
            "fsevents_uuid",
            "fsevents_event_id",
            "os_build",
            "total_bytes",
            "free_bytes",
            "options",
            "used_bytes",
            "atime_updates",
        ],
        "rowid",
    ),
    (
        "dirs",
        &[
            "id",
            "last_id",
            "files_end",
            "parent_id",
            "depth",
            "name",
            "apparent",
            "allocated",
            "cum_apparent",
            "cum_allocated",
            "cum_du_compatible",
            "n_files",
            "n_dirs",
            "mtime",
            "ctime",
            "max_mtime",
            "dev",
            "flags",
            "errors",
            "atime",
            "btime",
            "mode",
            "uid",
            "gid",
            "vanished",
        ],
        "id",
    ),
    (
        "files",
        &[
            "id",
            "parent_id",
            "name",
            "apparent",
            "allocated",
            "charged",
            "mtime",
            "ctime",
            "atime",
            "btime",
            "mode",
            "uid",
            "gid",
            "nlink",
            "kind",
            "flags",
            "ext",
        ],
        "id",
    ),
    (
        "hardlinks",
        &["dev", "ino", "first_id", "nlink", "seen"],
        "dev, ino",
    ),
    ("clones", &["dev", "clone_id", "first_id"], "dev, clone_id"),
    ("shared_members", &["id", "link_first", "clone_first"], "id"),
    ("scan_errors", &["dir_id", "name", "errno"], "dir_id, name"),
    ("type_stats", &["ext", "n", "allocated", "apparent"], "ext"),
];

/// A row as the scan says it should be: each column's name and value.
type Row = Vec<(&'static str, Value)>;

fn int(n: impl Into<i64>) -> Value {
    Value::Integer(n.into())
}

fn opt_int<T: Into<i64>>(n: Option<T>) -> Value {
    n.map_or(Value::Null, |n| Value::Integer(n.into()))
}

fn text(s: &str) -> Value {
    Value::Text(s.to_owned())
}

fn blob(b: &[u8]) -> Value {
    Value::Blob(b.to_vec())
}

fn flag(b: bool) -> Value {
    Value::Integer(i64::from(b))
}

/// Every table's rows as the scan says they should be, in each table's
/// order.
fn wanted(w: &Want<'_>) -> BTreeMap<&'static str, Vec<Row>> {
    let mut out = BTreeMap::new();
    out.insert("scan_meta", meta_rows(w));
    out.insert("scan_volumes", volume_rows(w));
    let (dirs, files, types) = entry_rows(w);
    out.insert("dirs", dirs);
    out.insert("files", files);
    out.insert("type_stats", types);
    let (links, clones, members) = shared_rows(w);
    out.insert("hardlinks", links);
    out.insert("clones", clones);
    out.insert("shared_members", members);
    out.insert("scan_errors", error_rows(w));
    out
}

/// `scan_meta`: the 27 keys, each with its value's type as the format
/// gives it.
fn meta_rows(w: &Want<'_>) -> Vec<Row> {
    let m = &w.s.meta;
    let attrs = match w.s.arena.attrs() {
        duscope_walk::Attrs::Full if !w.imported => "full",
        _ => "basic",
    };
    let mut rows: Vec<(&str, Value)> = vec![
        ("index_version", text("3.0")),
        ("scan_id", text(m.scan_id.as_str())),
        ("root", blob(&m.root)),
        ("root_as_given", blob(&m.root_as_given)),
        ("started_at", int(m.started_at)),
        ("finished_at", int(m.finished_at)),
        ("attrs", text(attrs)),
        ("options", text(&m.options)),
        ("platform", text(&m.platform)),
        ("scanning_uid", int(m.scanning_uid)),
        ("thread_count", int(bits(m.thread_count))),
        ("size_kind", text(m.size_kind)),
        ("volume_total", int(bits(m.volume_total))),
        ("volume_free", int(bits(m.volume_free))),
        ("unaccounted_bytes", opt_int(m.unaccounted_bytes.map(bits))),
        ("error_count", int(bits(m.error_count))),
        ("vanished_count", int(bits(m.vanished_count))),
        ("excluded_count", int(bits(m.excluded_count))),
        ("clones_unavailable", flag(m.clones_unavailable)),
        ("n_entries", int(w.s.len())),
        ("incremental", flag(m.incremental)),
        (
            "parent_scan_id",
            m.parent_scan_id.as_deref().map_or(Value::Null, text),
        ),
        ("source", text(&m.source)),
        ("tool_version", text(&m.tool_version)),
        ("sibling_order", text("bytewise")),
        ("times_absent", flag(w.s.arena.times_absent())),
        (
            "size_measure",
            if m.source == "import:gpscan" {
                text(m.size_kind)
            } else {
                Value::Null
            },
        ),
    ];
    rows.sort_by(|a, b| a.0.cmp(b.0));
    rows.into_iter()
        .map(|(key, value)| vec![("key", text(key)), ("value", value)])
        .collect()
}

/// `scan_volumes`: every volume the walk met, in the order it met them.
fn volume_rows(w: &Want<'_>) -> Vec<Row> {
    w.s.arena
        .volumes()
        .iter()
        .map(|v| {
            let duscope_walk::VolumeInfo {
                dev,
                mnt_id,
                mount_point,
                fs_type,
                class: _,
                read_only,
                case_sensitive,
                normalization,
                options,
                atime_updates,
                total_bytes,
                free_bytes,
                used_bytes,
                space: _,
                reason,
                fsevents,
            } = v;
            let mark = fsevents.as_ref();
            // A volume holds at least a block: a size of 0 is one the walk
            // did not read, and all three sizes are unknown then.
            let read = *total_bytes > 0;
            let size = |bytes: Option<u64>| opt_int(bytes.filter(|_| read).map(bits));
            vec![
                ("dev", int(bits(*dev))),
                ("mnt_id", int(bits(*mnt_id))),
                (
                    "mount_point",
                    blob(mount_point.as_os_str().as_encoded_bytes()),
                ),
                ("fs_type", text(fs_type)),
                ("read_only", flag(*read_only)),
                ("entered", flag(reason.is_none())),
                (
                    "reason",
                    reason.map_or(Value::Null, |r| text(reason_text(r))),
                ),
                ("case_sensitive", opt_int(case_sensitive.map(i64::from))),
                (
                    "normalization",
                    text(match normalization {
                        duscope_walk::Normalization::None => "none",
                        duscope_walk::Normalization::Insensitive => "insensitive",
                    }),
                ),
                ("fsevents_uuid", mark.map_or(Value::Null, |m| text(&m.uuid))),
                ("fsevents_event_id", opt_int(mark.map(|m| bits(m.event_id)))),
                ("os_build", mark.map_or(Value::Null, |m| text(&m.os_build))),
                ("total_bytes", size(Some(*total_bytes))),
                ("free_bytes", size(Some(*free_bytes))),
                ("options", text(&options.join(","))),
                ("used_bytes", size(*used_bytes)),
                (
                    "atime_updates",
                    atime_updates.map_or(Value::Null, |fact| {
                        text(match fact {
                            AtimeUpdates::EveryRead => "every_read",
                            AtimeUpdates::Daily => "daily",
                            AtimeUpdates::FirstRead => "first_read",
                            AtimeUpdates::Never => "never",
                        })
                    }),
                ),
            ]
        })
        .collect()
}

/// `dirs`, `files` and `type_stats`.
fn entry_rows(w: &Want<'_>) -> (Vec<Row>, Vec<Row>, Vec<Row>) {
    let s = w.s;
    let charges = s.rollup.charges();
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    // Each extension's files, counted as the totals count them: a later
    // link not at all, a file's bytes on disk only where it is charged
    // with them, each sum held at 2^64 - 1.
    let mut types: BTreeMap<&str, (u64, u64, u64)> = BTreeMap::new();
    for id in 0..s.len() {
        let view = s.view(id);
        let full = s.arena.full(view.idx);
        let (atime, btime) = w.times(full);
        let parent = (id != 0).then(|| s.parent_id(id));
        if let Some(facts) = w.dir(id) {
            let rec = facts.rec;
            dirs.push(vec![
                ("id", int(id)),
                ("last_id", int(rec.last_id)),
                ("files_end", int(rec.files_end)),
                ("parent_id", opt_int(parent)),
                ("depth", int(rec.depth)),
                ("name", blob(if id == 0 { &s.meta.root } else { view.name })),
                ("apparent", int(bits(view.apparent))),
                ("allocated", int(bits(view.allocated))),
                ("cum_apparent", int(bits(rec.cum_apparent))),
                ("cum_allocated", int(bits(rec.cum_allocated))),
                (
                    "cum_du_compatible",
                    int(bits(charges.du_compatible(&s.arena, facts.dir))),
                ),
                ("n_files", int(rec.n_files)),
                ("n_dirs", int(rec.n_dirs)),
                ("mtime", int(view.mtime_ns)),
                ("ctime", opt_int(w.ctime(view.ctime_ns))),
                ("max_mtime", int(rec.max_mtime_ns)),
                ("dev", int(bits(w.devs[&id]))),
                ("flags", int(w.dir_flags(id))),
                (
                    "errors",
                    opt_int(s.arena.unreadable().get(&facts.dir).copied()),
                ),
                ("atime", opt_int(atime)),
                ("btime", opt_int(btime)),
                ("mode", opt_int(full.map(|f| f.mode))),
                ("uid", opt_int(full.map(|f| f.uid))),
                ("gid", opt_int(full.map(|f| f.gid))),
                ("vanished", opt_int(w.vanished(facts.dir).map(bits))),
            ]);
            continue;
        }
        let is_charged = charges.charged(view.idx);
        let suffix = ext(view.name);
        if !charges.linked_away(view.idx) {
            let t = types.entry(suffix).or_default();
            t.0 = t.0.saturating_add(1);
            if is_charged {
                t.1 = t.1.saturating_add(view.allocated);
            }
            t.2 = t.2.saturating_add(view.apparent);
        }
        files.push(vec![
            ("id", int(id)),
            ("parent_id", int(parent.unwrap_or(0))),
            ("name", blob(view.name)),
            ("apparent", int(bits(view.apparent))),
            ("allocated", int(bits(view.allocated))),
            ("charged", flag(is_charged)),
            ("mtime", int(view.mtime_ns)),
            ("ctime", opt_int(w.ctime(view.ctime_ns))),
            ("atime", opt_int(atime)),
            ("btime", opt_int(btime)),
            ("mode", opt_int(full.map(|f| f.mode))),
            ("uid", opt_int(full.map(|f| f.uid))),
            ("gid", opt_int(full.map(|f| f.gid))),
            ("nlink", opt_int(w.nlink(view.nlink))),
            ("kind", text(kind_text(view.kind))),
            ("flags", int(w.file_flags(id))),
            ("ext", text(suffix)),
        ]);
    }
    let types = types
        .into_iter()
        .map(|(ext, (n, allocated, apparent))| {
            vec![
                ("ext", text(ext)),
                ("n", int(bits(n))),
                ("allocated", int(bits(allocated))),
                ("apparent", int(bits(apparent))),
            ]
        })
        .collect();
    (dirs, files, types)
}

/// `hardlinks`, `clones` and `shared_members`: each inode the scan met
/// more than one link of and each clone group, with the lowest id of
/// its members, and each member's groups.
fn shared_rows(w: &Want<'_>) -> (Vec<Row>, Vec<Row>, Vec<Row>) {
    let s = w.s;
    let charges = s.rollup.charges();
    let lowest = |members: &[EntryIdx]| members.iter().map(|&e| s.rollup.id_of(e)).min();
    let mut members: BTreeMap<u32, (Option<u32>, Option<u32>)> = BTreeMap::new();
    let mut links: Vec<Row> = Vec::new();
    for group in charges.hardlinks(&s.arena) {
        let first = lowest(&group.sites);
        for &site in &group.sites {
            members.entry(s.rollup.id_of(site)).or_default().0 = first;
        }
        let seen = u32::try_from(group.sites.len()).unwrap_or(u32::MAX);
        // An import's file that lists the links without their count: the
        // links it lists, and at least 2.
        let nlink = w.nlink(group.nlink).unwrap_or_else(|| {
            assert_eq!(group.nlink, NLINK_UNKNOWN);
            seen.max(2)
        });
        links.push(vec![
            ("dev", int(bits(group.dev))),
            ("ino", int(bits(group.ino))),
            ("first_id", opt_int(first)),
            ("nlink", int(nlink)),
            ("seen", int(seen)),
        ]);
    }
    let mut clones: Vec<Row> = Vec::new();
    for group in charges.clones(&s.arena) {
        let first = lowest(&group.members);
        for &member in &group.members {
            members.entry(s.rollup.id_of(member)).or_default().1 = first;
        }
        clones.push(vec![
            ("dev", int(bits(group.dev))),
            ("clone_id", int(bits(group.clone_id))),
            ("first_id", opt_int(first)),
        ]);
    }
    let by_key = |r: &Row| match (&r[0].1, &r[1].1) {
        (Value::Integer(a), Value::Integer(b)) => (*a, *b),
        _ => (0, 0),
    };
    links.sort_by_key(by_key);
    clones.sort_by_key(by_key);
    let members = members
        .into_iter()
        .map(|(id, (link, clone))| {
            vec![
                ("id", int(id)),
                ("link_first", opt_int(link)),
                ("clone_first", opt_int(clone)),
            ]
        })
        .collect();
    (links, clones, members)
}

/// `scan_errors`: each entry a directory of the scan listed and could not
/// read, once for its directory and name.
fn error_rows(w: &Want<'_>) -> Vec<Row> {
    let s = w.s;
    let mut seen: BTreeMap<(u32, Vec<u8>), i32> = BTreeMap::new();
    for e in s.arena.errors() {
        if !s.arena.has_dir(e.dir) {
            continue;
        }
        let dir = s.rollup.id_of(EntryIdx::from_raw(s.arena.dir(e.dir).entry));
        seen.entry((dir, e.name.as_bytes().to_vec()))
            .or_insert(e.errno);
    }
    seen.into_iter()
        .map(|((dir, name), errno)| {
            vec![
                ("dir_id", int(dir)),
                ("name", blob(&name)),
                ("errno", int(errno)),
            ]
        })
        .collect()
}

/// Every table of the file at `db`: its columns, and its rows in the
/// table's order.
fn read(db: &Connection, table: &str, order: &str) -> (Vec<String>, Vec<Vec<Value>>) {
    let mut stmt = db
        .prepare(&format!("SELECT * FROM {table} ORDER BY {order}"))
        .unwrap_or_else(|e| panic!("{table}: {e}"));
    let columns: Vec<String> = stmt.column_names().map(str::to_owned).collect();
    let n = columns.len();
    let rows = stmt
        .query_map([], |row| (0..n).map(|i| row.get::<_, Value>(i)).collect())
        .and_then(Iterator::collect)
        .unwrap_or_else(|e| panic!("{table}: {e}"));
    (columns, rows)
}

/// What differs between the file's tables and the scan, one line each.
pub(super) fn differences(w: &Want<'_>, db: &Connection) -> Vec<String> {
    let mut out = Vec::new();
    let mut wanted = wanted(w);
    let names: Vec<String> = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .and_then(|mut stmt| stmt.query_map([], |row| row.get(0))?.collect())
        .unwrap_or_default();
    let mut listed: Vec<&str> = TABLES.iter().map(|t| t.0).collect();
    listed.sort_unstable();
    if names != listed {
        out.push(format!(
            "the file's tables are {names:?}, the format's {listed:?}"
        ));
    }
    for (table, columns, order) in TABLES {
        let (got_columns, got) = read(db, table, order);
        if got_columns != columns {
            out.push(format!(
                "{table}: the file's columns are {got_columns:?}, the round trip names \
                 {columns:?}: say in tables.rs what a new column holds"
            ));
            continue;
        }
        let want = wanted.remove(table).unwrap_or_default();
        for row in &want {
            let names: Vec<&str> = row.iter().map(|&(name, _)| name).collect();
            assert_eq!(
                names, columns,
                "tables.rs builds {table}'s rows by its columns"
            );
        }
        compare(table, columns, &got, &want, &mut out);
    }
    out
}

/// The rows of `table` that differ, by the key its first column (two for
/// the tables keyed by two) gives.
fn compare(table: &str, columns: &[&str], got: &[Vec<Value>], want: &[Row], out: &mut Vec<String>) {
    if got.len() != want.len() {
        out.push(format!(
            "{table}: the file has {} rows, the scan {}",
            got.len(),
            want.len()
        ));
    }
    let keyed = |values: &[Value]| -> String {
        let width = if matches!(table, "hardlinks" | "clones" | "scan_errors") {
            2
        } else {
            1
        };
        format!("{:?}", &values[..width.min(values.len())])
    };
    let got_by: HashMap<String, &Vec<Value>> = got.iter().map(|r| (keyed(r), r)).collect();
    for (i, row) in want.iter().enumerate() {
        let values: Vec<Value> = row.iter().map(|(_, v)| v.clone()).collect();
        // The volumes have no key: compare them in the order met.
        let found = if table == "scan_volumes" {
            got.get(i)
        } else {
            got_by.get(&keyed(&values)).copied()
        };
        let Some(found) = found else {
            out.push(format!("{table}: no row {}", keyed(&values)));
            continue;
        };
        for (c, (have, should)) in found.iter().zip(&values).enumerate() {
            if have != should {
                out.push(format!(
                    "{table} {}: {} is {have:?} in the file, {should:?} in the scan",
                    keyed(&values),
                    columns[c]
                ));
            }
        }
    }
    let want_keys: std::collections::HashSet<String> = want
        .iter()
        .map(|row| keyed(&row.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>()))
        .collect();
    if table != "scan_volumes" {
        for row in got {
            if !want_keys.contains(&keyed(row)) {
                out.push(format!("{table}: a row the scan does not hold: {row:?}"));
            }
        }
    }
}
