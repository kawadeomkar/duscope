//! The reader's side: the saved scan read back through each way the verbs
//! read one, held to the scan's own values ([`Want`]) or, for a query a
//! verb answers, to the same query answered from the scan's arena
//! ([`ArenaView`]). The reader's types are destructured whole, with no
//! `..`: a field added to one does not compile here until this file says
//! what it must read back.
//!
//! The ways in, each named in the skill's coverage record:
//! [`Index::open`] and the metadata it reads ([`Index::meta`] and the facts
//! beside it); an entry by id through the caches ([`TreeView::node`], in
//! order and out of order), alone ([`Index::read_alone`]) and in its block,
//! apart and joined ([`Index::read_in_block`]); names and paths
//! ([`TreeView::name`], [`Index::lookup`], [`Index::below_root`]); children
//! ([`TreeView::child_dirs`], [`Index::dirs_in`], [`Index::files_named`]);
//! the range reads of `index/reader/range.rs`, through the export's walk
//! ([`interchange::walk`]); the volumes and what the scan left out
//! ([`Index::volumes`], [`Index::excluded`], [`Index::entered`],
//! [`Index::unreadable_dirs`], [`Index::errors_under`],
//! [`Index::scan_errors`]); the per-entry lookups ([`Index::first_link`],
//! [`Index::dir_dev`], [`TreeView::owner`]); the subtree tallies
//! ([`TreeView::volume_roots`], [`TreeView::subvolume_roots`],
//! [`TreeView::automount_points`], [`TreeView::dataless`]); the table
//! counts ([`Index::rows`]); the answers of `summary` and `by-type` for
//! each directory, and of `by-type`, `top` and `tree` for the whole scan
//! asked in the ways that read the file by other paths, `top`'s page by
//! page through its cursor; and each directory's largest files by each of
//! the plans ([`Index::largest_files`]).

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::Path;

use duscope_walk::{Attrs, DirId, Kind, Skip};

use super::want::{Want, kind_read, reason_text, storage_bits};
use crate::index::{Index, IndexVolume, ScanMeta};
use crate::interchange::{self, DirFacts, Row, RowKind};
use crate::query::{
    self, ArenaView, ByTypeQuery, Node, Plan, SizeKind, SortKey, Subtree, TopQuery, TreeQuery,
    TreeView, VolumeRoot,
};
use crate::rules::Classes;

/// What differs between the scan and what the reader reads back of it.
pub(super) fn differences(w: &Want<'_>) -> Vec<String> {
    let s = w.s;
    let mut out = Vec::new();
    let index = match Index::open(&s.file) {
        Ok(index) => index,
        Err(e) => return vec![format!("the saved scan does not open: {e}")],
    };
    metadata(w, &index, &mut out);
    entries(w, &index, &mut out);
    names(w, &index, &mut out);
    children(w, &index, &mut out);
    exported(w, &index, &mut out);
    left_out(w, &index, &mut out);
    lookups(w, &index, &mut out);
    tallies(w, &index, &mut out);
    answers(w, &index, &mut out);
    if let Some(failure) = index.failure() {
        out.push(format!("a read failed: {failure}"));
    }
    match index.quick_check() {
        Ok(problems) if problems.is_empty() => {}
        Ok(problems) => out.push(format!("quick_check: {problems:?}")),
        Err(e) => out.push(format!("quick_check: {e}")),
    }
    out
}

/// Pushes a line to `out` when `got` is not `want`.
#[allow(clippy::needless_pass_by_value)] // each call builds both
fn same<T: PartialEq + std::fmt::Debug>(out: &mut Vec<String>, what: &str, got: T, want: T) {
    if got != want {
        out.push(format!(
            "{what}: read back {got:?}, the scan holds {want:?}"
        ));
    }
}

/// The scan's metadata and the facts the reader derives from it.
fn metadata(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let ScanMeta {
        scan_id,
        root,
        root_as_given,
        started_at,
        finished_at,
        options,
        platform,
        scanning_uid,
        thread_count,
        size_kind,
        volume_total,
        volume_free,
        unaccounted_bytes,
        error_count,
        vanished_count,
        excluded_count,
        clones_unavailable,
        incremental,
        parent_scan_id,
        source,
        tool_version,
    } = index.meta().clone();
    let m = &s.meta;
    same(out, "meta.scan_id", &scan_id, &m.scan_id);
    same(out, "meta.root", &root, &m.root);
    same(out, "meta.root_as_given", &root_as_given, &m.root_as_given);
    same(out, "meta.started_at", started_at, m.started_at);
    same(out, "meta.finished_at", finished_at, m.finished_at);
    same(out, "meta.options", &options, &m.options);
    same(out, "meta.platform", &platform, &m.platform);
    same(out, "meta.scanning_uid", scanning_uid, m.scanning_uid);
    same(out, "meta.thread_count", thread_count, m.thread_count);
    same(out, "meta.size_kind", size_kind, m.size_kind);
    same(out, "meta.volume_total", volume_total, m.volume_total);
    same(out, "meta.volume_free", volume_free, m.volume_free);
    same(
        out,
        "meta.unaccounted_bytes",
        unaccounted_bytes,
        m.unaccounted_bytes,
    );
    same(out, "meta.error_count", error_count, m.error_count);
    same(out, "meta.vanished_count", vanished_count, m.vanished_count);
    same(out, "meta.excluded_count", excluded_count, m.excluded_count);
    same(
        out,
        "meta.clones_unavailable",
        clones_unavailable,
        m.clones_unavailable,
    );
    same(out, "meta.incremental", incremental, m.incremental);
    same(
        out,
        "meta.parent_scan_id",
        &parent_scan_id,
        &m.parent_scan_id,
    );
    same(out, "meta.source", &source, &m.source);
    same(out, "meta.tool_version", &tool_version, &m.tool_version);
    let full = s.arena.attrs() == Attrs::Full && !w.imported;
    same(out, "version", index.version(), "3.0");
    same(out, "attrs", index.attrs() == Attrs::Full, full);
    same(out, "full_attrs", index.full_attrs(), full);
    same(out, "imported", index.imported(), w.imported);
    same(
        out,
        "times_absent",
        index.times_absent(),
        s.arena.times_absent(),
    );
    same(out, "holds_ctimes", index.holds_ctimes(), !w.imported);
    same(
        out,
        "size_measure",
        index.size_measure(),
        (m.source == "import:gpscan").then_some(m.size_kind),
    );
    let root_mode = s.arena.full(s.idx(0)).map(|f| f.mode);
    same(
        out,
        "holds_modes",
        index.holds_modes(),
        full || (w.imported && root_mode.is_some()),
    );
    same(out, "len", index.len(), s.len());
    same(
        out,
        "root_path",
        index.root_path().as_os_str().as_bytes(),
        &m.root[..],
    );
}

/// Every entry by id: through the caches in order, and again out of order
/// on a file opened afresh; alone; and in its block, apart and joined.
fn entries(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let want: Vec<(Node, Vec<u8>)> = (0..s.len()).map(|id| w.node(id)).collect();
    let check = |out: &mut Vec<String>, how: &str, id: u32, got: &(Node, Vec<u8>)| {
        let (node, name) = &want[id as usize];
        nodes(out, &format!("{how} {id}"), &got.0, node);
        same(out, &format!("{how} {id}: name"), &got.1, name);
    };
    for id in 0..s.len() {
        let node = index.node(id);
        nodes(out, &format!("node {id}"), &node, &want[id as usize].0);
    }
    match Index::open(&s.file) {
        Ok(fresh) => {
            // From the last id down, then the odd ids, then the even: each
            // block's first reads miss it and read alone, its later ones
            // read the block.
            let ids = (0..s.len())
                .rev()
                .chain((0..s.len()).filter(|id| id % 2 == 1))
                .chain((0..s.len()).filter(|id| id % 2 == 0));
            for id in ids {
                nodes(
                    out,
                    &format!("node {id} out of order"),
                    &fresh.node(id),
                    &want[id as usize].0,
                );
            }
        }
        Err(e) => out.push(format!("the saved scan does not open again: {e}")),
    }
    for id in 0..s.len() {
        match index.read_alone(id) {
            Ok(got) => check(out, "alone", id, &got),
            Err(e) => out.push(format!("alone {id}: {e}")),
        }
    }
    for start in (0..s.len()).step_by(256) {
        for joined in [false, true] {
            let how = if joined { "joined block" } else { "block" };
            match index.read_in_block(start, joined) {
                Ok(got) => {
                    let end = (start + 256).min(s.len());
                    same(
                        out,
                        &format!("{how} from {start}: entries"),
                        got.len(),
                        (end - start) as usize,
                    );
                    for (id, got) in (start..end).zip(&got) {
                        check(out, how, id, got);
                    }
                }
                Err(e) => out.push(format!("{how} from {start}: {e}")),
            }
        }
    }
}

/// Field by field, so that a difference names the field.
#[allow(clippy::too_many_lines)] // a node's fields, in their order
fn nodes(out: &mut Vec<String>, what: &str, got: &Node, want: &Node) {
    let Node {
        id,
        parent,
        depth,
        kind,
        allocated,
        apparent,
        file_count,
        dir_count,
        mtime_ns,
        max_mtime_ns,
        ctime_ns,
        atime_ns,
        btime_ns,
        mode,
        nlink,
        charged,
        linked_away,
        flags,
        upper_bound,
        unreadable,
        automount,
        files_end,
        last_id,
    } = *got;
    let fields: [(&str, String, String); 23] = [
        ("id", id.to_string(), want.id.to_string()),
        ("parent", parent.to_string(), want.parent.to_string()),
        ("depth", depth.to_string(), want.depth.to_string()),
        ("kind", format!("{kind:?}"), format!("{:?}", want.kind)),
        (
            "allocated",
            allocated.to_string(),
            want.allocated.to_string(),
        ),
        ("apparent", apparent.to_string(), want.apparent.to_string()),
        (
            "file_count",
            file_count.to_string(),
            want.file_count.to_string(),
        ),
        (
            "dir_count",
            dir_count.to_string(),
            want.dir_count.to_string(),
        ),
        ("mtime_ns", mtime_ns.to_string(), want.mtime_ns.to_string()),
        (
            "max_mtime_ns",
            max_mtime_ns.to_string(),
            want.max_mtime_ns.to_string(),
        ),
        ("ctime_ns", ctime_ns.to_string(), want.ctime_ns.to_string()),
        (
            "atime_ns",
            format!("{atime_ns:?}"),
            format!("{:?}", want.atime_ns),
        ),
        (
            "btime_ns",
            format!("{btime_ns:?}"),
            format!("{:?}", want.btime_ns),
        ),
        ("mode", format!("{mode:?}"), format!("{:?}", want.mode)),
        ("nlink", nlink.to_string(), want.nlink.to_string()),
        ("charged", charged.to_string(), want.charged.to_string()),
        (
            "linked_away",
            linked_away.to_string(),
            want.linked_away.to_string(),
        ),
        ("flags", format!("{flags:?}"), format!("{:?}", want.flags)),
        (
            "upper_bound",
            upper_bound.to_string(),
            want.upper_bound.to_string(),
        ),
        (
            "unreadable",
            unreadable.to_string(),
            want.unreadable.to_string(),
        ),
        (
            "automount",
            automount.to_string(),
            want.automount.to_string(),
        ),
        (
            "files_end",
            files_end.to_string(),
            want.files_end.to_string(),
        ),
        ("last_id", last_id.to_string(), want.last_id.to_string()),
    ];
    for (field, got, want) in fields {
        if got != want {
            out.push(format!(
                "{what}: {field} read back {got}, the scan holds {want}"
            ));
        }
    }
}

/// Each entry's name and path, and each found again by its path.
fn names(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let root = Path::new(OsStr::from_bytes(&s.meta.root));
    let root_name = root
        .file_name()
        .map_or(root.as_os_str().as_bytes(), OsStr::as_bytes);
    for id in 0..s.len() {
        let name: &[u8] = if id == 0 { root_name } else { s.view(id).name };
        same(out, &format!("name {id}"), &index.name(id)[..], name);
        let components = w.components(id);
        same(
            out,
            &format!("path {id}"),
            index.path(id),
            components.join(&b'/'),
        );
        same(
            out,
            &format!("abs_path {id}"),
            query::abs_path(index, id),
            w.abs_path(id),
        );
        same(
            out,
            &format!("lookup of entry {id}"),
            index.lookup(components.iter().map(Vec::as_slice)),
            Some(id),
        );
        let abs = w.abs_path(id);
        same(
            out,
            &format!("below_root of entry {id}"),
            index.below_root(Path::new(OsStr::from_bytes(&abs))),
            Some(components.iter().map(Vec::as_slice).collect()),
        );
    }
}

/// Each directory's children: its subdirectories, the directories of its
/// subtree page by page, and its own files by name.
fn children(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let arena = ArenaView::new(&s.arena, &s.rollup, s.root());
    for id in 0..s.len() {
        let Some(facts) = w.dir(id) else { continue };
        let last = facts.rec.last_id;
        same(
            out,
            &format!("child_dirs {id}"),
            index.child_dirs(id),
            arena.child_dirs(id),
        );
        let dirs: Vec<(u32, u32, u32, u32, Vec<u8>)> = index
            .dirs_in(id, last)
            .map(|row| {
                let crate::index::reader::DirRow {
                    id,
                    parent,
                    files_end,
                    last_id,
                    name,
                } = row;
                (id, parent, files_end, last_id, name)
            })
            .collect();
        let want_dirs: Vec<(u32, u32, u32, u32, Vec<u8>)> = (id..=last)
            .filter_map(|d| {
                let f = w.dir(d)?;
                let (_, name) = w.node(d);
                let parent = if d == 0 { 0 } else { s.parent_id(d) };
                Some((d, parent, f.rec.files_end, f.rec.last_id, name))
            })
            .collect();
        same(out, &format!("dirs_in {id}"), dirs, want_dirs);
        let own: Vec<(u32, u32, Vec<u8>)> = (id + 1..=facts.rec.files_end)
            .map(|f| (f, id, s.view(f).name.to_vec()))
            .collect();
        let asked: Vec<&[u8]> = own.iter().map(|(_, _, name)| name.as_slice()).collect();
        if let Some(rows) = index.files_named(id, last, &asked) {
            let got: Vec<(u32, u32, Vec<u8>)> = rows
                .map(|row| {
                    let crate::index::reader::FileRow { id, parent, name } = row;
                    (id, parent, name)
                })
                .collect();
            same(out, &format!("files_named {id}"), got, own);
        }
    }
}

/// The export's walk over the whole scan (the range reads), each row held
/// to the entry.
#[allow(clippy::too_many_lines)] // a row's fields, in their order
fn exported(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let charges = s.rollup.charges();
    let inodes: BTreeMap<u32, (u64, u64)> = charges
        .hardlinks(&s.arena)
        .flat_map(|g| {
            g.sites
                .iter()
                .map(|&e| (s.rollup.id_of(e), (g.dev, g.ino)))
                .collect::<Vec<_>>()
        })
        .collect();
    // The not-entered volumes' mount points, as ncdu names their reasons.
    let unentered: BTreeMap<Vec<u8>, &str> = s
        .arena
        .volumes()
        .iter()
        .filter_map(|v| {
            let reason = match v.reason? {
                Skip::Kernel => "kernfs",
                Skip::Firmlinked => "frmlnk",
                Skip::Excluded | Skip::ExcludedCache => "pattern",
                _ => "otherfs",
            };
            Some((v.mount_point.as_os_str().as_bytes().to_vec(), reason))
        })
        .collect();
    let mut rows: Vec<Row> = Vec::new();
    if let Err(e) = interchange::walk(index, 0, |row| {
        rows.push(row.clone());
        Ok(())
    }) {
        out.push(format!("the export's walk: {e}"));
        return;
    }
    same(out, "the export's rows", rows.len(), s.len() as usize);
    for (id, row) in (0..s.len()).zip(&rows) {
        let Row {
            id: got_id,
            depth,
            name,
            kind,
            apparent,
            allocated,
            charged,
            later_link,
            mtime_ns,
            atime_ns,
            btime_ns,
            mode,
            uid,
            gid,
            nlink,
            inode,
            excluded,
            dir,
        } = row.clone();
        let view = s.view(id);
        let full = s.arena.full(view.idx);
        let (atime, btime) = w.times(full);
        let (node, _) = w.node(id);
        let what = |field: &str| format!("export row {id}: {field}");
        same(out, &what("id"), got_id, id);
        same(out, &what("depth"), depth, node.depth);
        let want_name = if id == 0 {
            w.abs_path(0)
        } else {
            view.name.to_vec()
        };
        same(out, &what("name"), name, want_name);
        let want_kind = match kind_read(view.kind) {
            Kind::Dir => RowKind::Dir,
            Kind::File => RowKind::File,
            Kind::Symlink => RowKind::Symlink,
            _ => RowKind::Other,
        };
        same(out, &what("kind"), kind, want_kind);
        same(out, &what("apparent"), apparent, view.apparent);
        same(out, &what("allocated"), allocated, view.allocated);
        same(out, &what("charged"), charged, node.charged);
        same(out, &what("later_link"), later_link, node.linked_away);
        same(out, &what("mtime_ns"), mtime_ns, view.mtime_ns);
        same(out, &what("atime_ns"), atime_ns, atime);
        same(out, &what("btime_ns"), btime_ns, btime);
        same(out, &what("mode"), mode, full.map(|f| f.mode));
        same(out, &what("uid"), uid, full.map(|f| f.uid));
        same(out, &what("gid"), gid, full.map(|f| f.gid));
        let want_nlink = if view.dir.is_some() {
            Some(1)
        } else {
            w.nlink(view.nlink).map(u64::from)
        };
        same(out, &what("nlink"), nlink, want_nlink);
        same(out, &what("inode"), inode, inodes.get(&id).copied());
        let want_excluded = w.dir(id).and_then(|f| {
            let flags = w.dir_flags(id);
            if flags & (1024 | 2048) != 0 {
                Some("pattern")
            } else if flags & 16384 != 0 {
                Some("otherfs")
            } else if id == 0 {
                None
            } else if w.imported {
                // An import holds no volumes: what its file says of a mount
                // the tool did not enter is the importer's skip, held out
                // until the import saves it.
                match s.arena.skipped().get(&f.dir) {
                    Some(_) if held_out_import_unentered_mount(w, f.dir) => None,
                    Some(Skip::Kernel) => Some("kernfs"),
                    Some(Skip::Firmlinked) => Some("frmlnk"),
                    Some(Skip::OneFileSystem) => Some("otherfs"),
                    _ => None,
                }
            } else {
                unentered.get(&w.abs_path(id)).copied()
            }
        });
        same(out, &what("excluded"), excluded, want_excluded);
        let want_dir = w.dir(id).map(|f| DirFacts {
            last_id: f.rec.last_id,
            dev: w.devs[&id],
            cum_apparent: f.rec.cum_apparent,
            cum_allocated: f.rec.cum_allocated,
            unreadable: s.arena.unreadable().contains_key(&f.dir),
        });
        if let (Some(got), Some(want)) = (dir, want_dir) {
            let DirFacts {
                last_id,
                dev,
                cum_apparent,
                cum_allocated,
                unreadable,
            } = got;
            same(out, &what("dir.last_id"), last_id, want.last_id);
            same(out, &what("dir.dev"), dev, want.dev);
            same(
                out,
                &what("dir.cum_apparent"),
                cum_apparent,
                want.cum_apparent,
            );
            same(
                out,
                &what("dir.cum_allocated"),
                cum_allocated,
                want.cum_allocated,
            );
            same(out, &what("dir.unreadable"), unreadable, want.unreadable);
        } else {
            same(out, &what("dir"), dir.is_some(), want_dir.is_some());
        }
    }
}

/// The volumes, and what the scan listed without entering or could not
/// read.
#[allow(clippy::too_many_lines)] // each list, in the reader's order
fn left_out(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let volumes = index.volumes();
    same(out, "volumes", volumes.len(), s.arena.volumes().len());
    for (i, (got, v)) in volumes.into_iter().zip(s.arena.volumes()).enumerate() {
        let IndexVolume {
            dev,
            mount_point,
            fs_type,
            read_only,
            entered,
            reason,
            total_bytes,
            free_bytes,
            used_bytes,
            options,
            atime_updates,
        } = got;
        let what = |field: &str| format!("volume {i}: {field}");
        same(out, &what("dev"), dev, v.dev);
        same(
            out,
            &what("mount_point"),
            &mount_point[..],
            v.mount_point.as_os_str().as_bytes(),
        );
        same(out, &what("fs_type"), &fs_type, &v.fs_type);
        same(out, &what("read_only"), read_only, v.read_only);
        same(out, &what("entered"), entered, v.reason.is_none());
        same(
            out,
            &what("reason"),
            reason.as_deref(),
            v.reason.map(reason_text),
        );
        // A volume whose sizes the walk did not read, which says so with a
        // size of 0, has none of the three.
        let read = v.total_bytes > 0;
        same(
            out,
            &what("total_bytes"),
            total_bytes,
            read.then_some(v.total_bytes),
        );
        same(
            out,
            &what("free_bytes"),
            free_bytes,
            read.then_some(v.free_bytes),
        );
        same(
            out,
            &what("used_bytes"),
            used_bytes,
            v.used_bytes.filter(|_| read),
        );
        same(out, &what("options"), options, v.options.clone());
        same(out, &what("atime_updates"), atime_updates, v.atime_updates);
    }
    // The directories the excludes kept out, as the scan holds them.
    let mut excluded: Vec<(u32, &str)> = s
        .arena
        .skipped()
        .iter()
        .filter_map(|(&dir, &skip)| {
            let reason = match skip {
                Skip::Excluded => "excluded",
                Skip::ExcludedCache => "excluded_cache",
                Skip::Containers => "skipped_containers",
                _ => return None,
            };
            Some((s.dir_id(dir), reason))
        })
        .collect();
    excluded.sort_unstable();
    same(out, "excluded", index.excluded(), excluded);
    let unreadable: BTreeSet<u32> = s.arena.unreadable().keys().map(|&d| s.dir_id(d)).collect();
    let mut errors: Vec<(u32, Option<Vec<u8>>, i32)> = s
        .arena
        .unreadable()
        .iter()
        .map(|(&d, &errno)| (s.dir_id(d), None, errno))
        .collect();
    let mut named: BTreeMap<(u32, Vec<u8>), i32> = BTreeMap::new();
    for e in s.arena.errors() {
        named
            .entry((s.dir_id(e.dir), e.name.as_bytes().to_vec()))
            .or_insert(e.errno);
    }
    errors.extend(
        named
            .iter()
            .map(|((d, name), &errno)| (*d, Some(name.clone()), errno)),
    );
    errors.sort();
    match index.scan_errors() {
        Ok(mut got) => {
            got.sort();
            same(out, "scan_errors", got, errors);
        }
        Err(e) => out.push(format!("scan_errors: {e}")),
    }
    for id in 0..s.len() {
        let Some(facts) = w.dir(id) else {
            same(out, &format!("entered {id}"), index.entered(id), true);
            continue;
        };
        let last = facts.rec.last_id;
        let not_entered = s.arena.skipped().contains_key(&facts.dir)
            && !held_out_import_unentered_mount(w, facts.dir)
            || s.arena.unreadable().contains_key(&facts.dir);
        same(
            out,
            &format!("entered {id}"),
            index.entered(id),
            !not_entered,
        );
        let under = unreadable.range(id..=last).count() as u64;
        same(
            out,
            &format!("unreadable_dirs {id}"),
            index.unreadable_dirs(id, last),
            under,
        );
        let entries = named
            .keys()
            .filter(|(d, _)| (id..=last).contains(d))
            .count() as u64;
        same(
            out,
            &format!("errors_under {id}"),
            index.errors_under(id, last),
            under + entries,
        );
    }
}

/// The lookups of one entry: its first link, its directory's device, its
/// owner; and each table's count of rows.
fn lookups(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let charges = s.rollup.charges();
    let mut first: BTreeMap<u32, u32> = BTreeMap::new();
    for group in charges.hardlinks(&s.arena) {
        let ids: Vec<u32> = group.sites.iter().map(|&e| s.rollup.id_of(e)).collect();
        let lowest = ids.iter().copied().min().unwrap_or_default();
        for id in ids {
            first.insert(id, lowest);
        }
    }
    for id in 0..s.len() {
        same(
            out,
            &format!("first_link {id}"),
            index.first_link(id),
            first.get(&id).copied(),
        );
        same(
            out,
            &format!("dir_dev {id}"),
            index.dir_dev(id),
            w.devs.get(&id).copied(),
        );
        let owner = s.arena.full(s.idx(id)).map(|f| (f.uid, f.gid));
        same(out, &format!("owner {id}"), index.owner(id), owner);
    }
    let dirs = u64::try_from(w.devs.len()).unwrap();
    let root = w.node(0).0;
    for (table, count) in [
        ("dirs", dirs),
        ("files", root.file_count),
        ("shared_members", charges_members(w)),
        ("scan_volumes", s.arena.volumes().len() as u64),
    ] {
        same(
            out,
            &format!("rows of {table}"),
            index.rows(table).ok().flatten(),
            Some(count),
        );
    }
}

/// The entries in a hard-link or clone group.
fn charges_members(w: &Want<'_>) -> u64 {
    let s = w.s;
    let charges = s.rollup.charges();
    let mut ids: BTreeSet<u32> = BTreeSet::new();
    for g in charges.hardlinks(&s.arena) {
        ids.extend(g.sites.iter().map(|&e| s.rollup.id_of(e)));
    }
    for g in charges.clones(&s.arena) {
        ids.extend(g.members.iter().map(|&e| s.rollup.id_of(e)));
    }
    ids.len() as u64
}

/// The tallies of each directory's subtree, by what the format says each
/// one is: the directories where the device changes (`dirs.dev`), those
/// flagged `subvolume` (bit 7) or `automount` (bit 14), and the dataless
/// files (bit 2) that are no later link.
fn tallies(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let charges = s.rollup.charges();
    let root_of = |d: u32| {
        let f = w.dir(d)?;
        Some(VolumeRoot {
            id: d,
            last: f.rec.last_id,
            dev: w.devs[&d],
            allocated: f.rec.cum_allocated,
            apparent: f.rec.cum_apparent,
            du_compatible: charges.du_compatible(&s.arena, f.dir),
        })
    };
    for id in 0..s.len() {
        let Some(facts) = w.dir(id) else { continue };
        let range = id..=facts.rec.last_id;
        let volumes: Vec<VolumeRoot> = range
            .clone()
            .filter(|&d| {
                d == id
                    || w.dir(d)
                        .is_some_and(|_| w.devs[&d] != w.devs[&s.parent_id(d)])
            })
            .filter_map(root_of)
            .collect();
        same(
            out,
            &format!("volume_roots {id}"),
            roots(&index.volume_roots(id)),
            roots(&volumes),
        );
        let subvolumes: Vec<VolumeRoot> = range
            .clone()
            .filter(|&d| {
                w.dir(d)
                    .is_some_and(|f| storage_bits(f.view.flags) & 128 != 0)
            })
            .filter_map(root_of)
            .collect();
        same(
            out,
            &format!("subvolume_roots {id}"),
            roots(&index.subvolume_roots(id)),
            roots(&subvolumes),
        );
        let automounts = range
            .clone()
            .filter(|&d| {
                w.dir(d)
                    .is_some_and(|f| f.rec.flags & crate::arena::DirRec::AUTOMOUNT != 0)
            })
            .count() as u64;
        same(
            out,
            &format!("automount_points {id}"),
            index.automount_points(id),
            automounts,
        );
        let mut dataless = query::Dataless::default();
        for f in range {
            let view = s.view(f);
            if view.dir.is_none()
                && storage_bits(view.flags) & 4 != 0
                && !charges.linked_away(view.idx)
            {
                dataless.files += 1;
                dataless.apparent += view.apparent;
                if charges.charged(view.idx) {
                    dataless.allocated += view.allocated;
                }
            }
        }
        same(out, &format!("dataless {id}"), index.dataless(id), dataless);
    }
}

/// Volume roots, field by field.
fn roots(roots: &[VolumeRoot]) -> Vec<(u32, u32, u64, u64, u64, u64)> {
    roots
        .iter()
        .map(|r| {
            let VolumeRoot {
                id,
                last,
                dev,
                allocated,
                apparent,
                du_compatible,
            } = *r;
            (id, last, dev, allocated, apparent, du_compatible)
        })
        .collect()
}

/// `summary` and `by-type` for each directory; `by-type` and `tree` of the
/// whole scan, asked in ways that read the file by other paths or order
/// the rows otherwise ([`whole`]); `top` of the whole scan, page by page
/// ([`ranked`]); and each directory's largest files by each plan
/// ([`plans`]): each held to the same query of the scan's arena.
fn answers(w: &Want<'_>, index: &Index, out: &mut Vec<String>) {
    let s = w.s;
    let arena = ArenaView::new(&s.arena, &s.rollup, s.root());
    let unexecuted = Reading::without_execute_bits(&arena, held_out_import_executables(w, index));
    let classes = Classes::vendored();
    let unentered: Vec<u64> = s
        .arena
        .volumes()
        .iter()
        .filter(|v| v.reason.is_some())
        .map(|v| v.dev)
        .collect();
    for id in 0..s.len() {
        let Some(facts) = w.dir(id) else { continue };
        let (saved, live) = (Subtree::new(index, id), Subtree::new(&arena, id));
        let held_out = held_out_bind_mounts(w, id, facts.rec.last_id);
        // Each side's answer, or its panic, is compared.
        let answer = |view: &dyn TreeView| {
            panic::catch_unwind(AssertUnwindSafe(|| {
                summary(query::summary(view, &unentered), &held_out)
            }))
            .map_err(|e| panic_text(&*e))
        };
        let (got, want) = (answer(&saved), answer(&live));
        // Delete this when the sums saturate.
        let past = |view: &dyn TreeView| {
            let mut sums: BTreeMap<u64, [u64; 3]> = BTreeMap::new();
            view.volume_roots(0)
                .iter()
                .enumerate()
                .filter(|&(i, r)| i == 0 || !unentered.contains(&r.dev))
                .any(|(_, r)| {
                    let sum = sums.entry(r.dev).or_default();
                    match [
                        sum[0].checked_add(r.allocated),
                        sum[1].checked_add(r.apparent),
                        sum[2].checked_add(r.du_compatible),
                    ] {
                        [Some(allocated), Some(apparent), Some(du)] => {
                            *sum = [allocated, apparent, du];
                            false
                        }
                        _ => true,
                    }
                })
        };
        let held = match (&got, &want) {
            (Err(_), Ok(_)) => past(&saved),
            (Ok(_), Err(_)) => past(&live),
            _ => false,
        };
        if !held {
            same(out, &format!("summary of {id}"), got, want);
        }
        for size in [SizeKind::Allocated, SizeKind::Apparent] {
            let q = super::by_type_query(&classes, size);
            by_types(
                out,
                &format!("by-type of {id} in {size:?} bytes"),
                &q,
                [&saved, &live, &Subtree::new(&unexecuted, id)],
                !unexecuted.held.is_empty(),
            );
        }
    }
    whole(index, &arena, &unexecuted, &classes, out);
    let bounded = Reading::allocated_as_zero(&arena, held_out_allocated_past_signed(w));
    ranked(index, &bounded, out);
    plans(w, index, &arena, &bounded, out);
}

/// `by-type`'s rows of `q` read back from `saved`, held to the scan's
/// (`live`). Where `held` (an import that holds modes), `q` is one that a
/// saved scan answers from `type_stats` (allocated bytes, no filter, not by
/// the newest file) and the two differ, held instead to those of the scan
/// read as `type_stats` reads it until by-type reads modes on every path
/// ([`held_out_import_executables`]): the held-out files, and no other,
/// read without their execute bits.
fn by_types(
    out: &mut Vec<String>,
    what: &str,
    q: &ByTypeQuery<'_>,
    [saved, live, unexecuted]: [&dyn TreeView; 3],
    held: bool,
) {
    let rows = |view: &dyn TreeView| query::by_type(view, q).entries;
    let (got, want) = (rows(saved), rows(live));
    let from_tables =
        q.size == SizeKind::Allocated && q.filters.is_empty() && q.sort != SortKey::Mtime;
    if held && from_tables && got != want {
        same(out, &format!("{what}, held out"), got, rows(unexecuted));
    } else {
        same(out, what, got, want);
    }
}

/// `by-type` and `tree` of the whole scan, asked in ways that take other
/// paths through the saved scan or order the rows otherwise: `by-type` by
/// file count reversed with one class, by newest file with one example, by
/// name, and with a filter, each of which walks a saved scan's nodes where
/// the default query reads `type_stats`; `tree` to depth 1 with a limit,
/// to depth 4 by file count reversed, by path with a filter and a share
/// below which rows are left out, and by newest file with a limit.
fn whole(
    index: &Index,
    arena: &ArenaView<'_>,
    unexecuted: &Reading<'_>,
    classes: &Classes,
    out: &mut Vec<String>,
) {
    let min_size = || query::Filters {
        min_size: Some(1),
        ..query::Filters::default()
    };
    for size in [SizeKind::Allocated, SizeKind::Apparent] {
        let by_type = || super::by_type_query(classes, size);
        let asks = [
            (
                "by count, reversed, one class",
                ByTypeQuery {
                    sort: SortKey::Count,
                    reverse: true,
                    limit: Some(1),
                    ..by_type()
                },
            ),
            (
                "by newest file, one example",
                ByTypeQuery {
                    sort: SortKey::Mtime,
                    examples: 1,
                    ..by_type()
                },
            ),
            (
                "by name",
                ByTypeQuery {
                    sort: SortKey::Path,
                    ..by_type()
                },
            ),
            (
                "of files of a byte or more",
                ByTypeQuery {
                    filters: min_size(),
                    ..by_type()
                },
            ),
        ];
        for (how, q) in &asks {
            by_types(
                out,
                &format!("by-type {how} in {size:?} bytes"),
                q,
                [index, arena, unexecuted],
                !unexecuted.held.is_empty(),
            );
        }
        let tree = || TreeQuery {
            size,
            ..TreeQuery::default()
        };
        let asks = [
            (
                "to depth 1, two rows",
                TreeQuery {
                    depth: Some(1),
                    limit: Some(2),
                    ..tree()
                },
            ),
            (
                "to depth 4 by count, reversed",
                TreeQuery {
                    depth: Some(4),
                    sort: SortKey::Count,
                    reverse: true,
                    ..tree()
                },
            ),
            (
                "by path, a byte or more, 10% or more",
                TreeQuery {
                    sort: SortKey::Path,
                    filters: min_size(),
                    min_pct: 10.0,
                    ..tree()
                },
            ),
            (
                "by newest, three rows",
                TreeQuery {
                    sort: SortKey::Mtime,
                    limit: Some(3),
                    ..tree()
                },
            ),
        ];
        for (how, q) in &asks {
            same(
                out,
                &format!("tree {how} in {size:?} bytes"),
                query::tree(index, q),
                query::tree(arena, q),
            );
        }
    }
}

/// The most pages of one query [`ranked`] reads: enough for every page of
/// a proptest tree's files at one a page, where the limit cuts through each
/// run of equal sizes.
const PAGES: usize = 24;

/// `top` of the whole scan, page by page through each side's own cursor:
/// the largest files at the verb's default limit and at limits that cut
/// through runs of equal sizes, which a saved scan ranks with its plans
/// ([`Index::largest_files_past`]) and the scan's arena with a walk; to a
/// depth, and with the filters the plans read as a cut (kinds, a minimum
/// and a maximum size, a minimum and a maximum depth, a window of
/// modification times and a time before which they fall); by path and
/// reversed, which both rank with a walk, ties by path (two pages: each
/// ranks every file again); and the directories at the verb's depth and
/// deeper, cut through and not. Where the scan holds a file whose
/// allocated size passes 2^63 - 1, the files ranked by allocated bytes are
/// asked from a byte up and held to `bounded`
/// ([`held_out_allocated_past_signed`]).
#[allow(clippy::too_many_lines)] // one list of the queries asked
fn ranked(index: &Index, bounded: &Reading<'_>, out: &mut Vec<String>) {
    let files = |limit| TopQuery {
        files: true,
        limit: Some(limit),
        ..TopQuery::default()
    };
    let filtered = |limit, filters| TopQuery {
        filters,
        ..files(limit)
    };
    let dirs = |limit, depth, cut_through| TopQuery {
        limit: Some(limit),
        depth,
        cut_through,
        ..TopQuery::default()
    };
    for size in [SizeKind::Allocated, SizeKind::Apparent] {
        let asks = [
            ("files", files(25), PAGES),
            ("files, one a page", files(1), PAGES),
            ("files, three a page", files(3), PAGES),
            (
                "files to depth 1, two a page",
                TopQuery {
                    depth: Some(1),
                    ..files(2)
                },
                PAGES,
            ),
            (
                "regular files of a byte or more, two a page",
                filtered(
                    2,
                    query::Filters {
                        min_size: Some(1),
                        kinds: vec!["file"],
                        ..query::Filters::default()
                    },
                ),
                PAGES,
            ),
            (
                "symlinks and other kinds, two a page",
                filtered(
                    2,
                    query::Filters {
                        kinds: vec!["symlink", "other"],
                        ..query::Filters::default()
                    },
                ),
                PAGES,
            ),
            (
                "files of 4,096 bytes or less at depths 2 to 3, two a page",
                filtered(
                    2,
                    query::Filters {
                        max_size: Some(4096),
                        min_depth: Some(2),
                        max_depth: Some(3),
                        ..query::Filters::default()
                    },
                ),
                PAGES,
            ),
            (
                "files modified from 1 ns to before 13 ns, two a page",
                filtered(
                    2,
                    query::Filters {
                        after: Some(1),
                        before: Some(13),
                        ..query::Filters::default()
                    },
                ),
                PAGES,
            ),
            (
                "files modified before 1970",
                filtered(
                    25,
                    query::Filters {
                        before: Some(0),
                        ..query::Filters::default()
                    },
                ),
                PAGES,
            ),
            (
                "files by path, three a page",
                TopQuery {
                    sort: SortKey::Path,
                    ..files(3)
                },
                2,
            ),
            (
                "files reversed, three a page",
                TopQuery {
                    reverse: true,
                    ..files(3)
                },
                2,
            ),
            ("directories, cut through", dirs(25, None, true), PAGES),
            (
                "directories to depth 2, cut through, two a page",
                dirs(2, Some(2), true),
                PAGES,
            ),
            (
                "directories to depth 3, two a page",
                dirs(2, Some(3), false),
                PAGES,
            ),
        ];
        for (how, q, pages) in asks {
            let mut q = TopQuery { size, ..q };
            let live: &dyn TreeView = if size == SizeKind::Allocated
                && !bounded.held.is_empty()
                && q.files
                && q.sort == SortKey::Size
                && !q.reverse
            {
                q.filters.min_size = Some(q.filters.min_size.unwrap_or(0).max(1));
                bounded
            } else {
                bounded.view
            };
            let (mut saved_after, mut live_after) = (None, None);
            for page in 0..pages {
                let saved = query::top(
                    index,
                    &TopQuery {
                        after: saved_after,
                        ..q.clone()
                    },
                );
                let live = query::top(
                    live,
                    &TopQuery {
                        after: live_after,
                        ..q.clone()
                    },
                );
                (saved_after, live_after) = (saved.next, live.next);
                same(
                    out,
                    &format!("top {how} in {size:?} bytes, page {page}"),
                    saved,
                    live,
                );
                if saved_after.is_none() || live_after.is_none() {
                    break;
                }
            }
        }
    }
}

/// The largest files of the root and of each directory that holds files
/// of its own, read with each plan, forced, as `top --files` of the
/// directory asks them, at a limit that cuts through runs of equal sizes:
/// by the subtree's range, by a walk of the size index, and by its
/// directories at the depths kept, of any depth and of the directory's own
/// files alone; held to the scan's arena's ranking. Where the subtree
/// holds a file whose allocated size passes 2^63 - 1, its files by
/// allocated bytes are read from a byte up and held to `bounded`
/// ([`held_out_allocated_past_signed`]).
fn plans(
    w: &Want<'_>,
    index: &Index,
    arena: &ArenaView<'_>,
    bounded: &Reading<'_>,
    out: &mut Vec<String>,
) {
    for id in 0..w.s.len() {
        let Some(facts) = w.dir(id) else { continue };
        if id != 0 && arena.node(id).files_end == id {
            continue;
        }
        let unbounded = bounded.held.range(id..=facts.rec.last_id).next().is_some();
        for size in [SizeKind::Allocated, SizeKind::Apparent] {
            let held = unbounded && size == SizeKind::Allocated;
            let live = if held {
                Subtree::new(bounded as &dyn TreeView, id)
            } else {
                Subtree::new(arena as &dyn TreeView, id)
            };
            for depth in [None, Some(1)] {
                let q = TopQuery {
                    files: true,
                    depth,
                    limit: Some(2),
                    size,
                    filters: query::Filters {
                        min_size: held.then_some(1),
                        ..query::Filters::default()
                    },
                    ..TopQuery::default()
                };
                let rows = query::top_rows(&live, &q);
                let want: Result<_, String> = Ok((
                    rows.ids.iter().map(|&i| i + id).collect::<Vec<u32>>(),
                    rows.total_count,
                ));
                for plan in [Plan::Range, Plan::Walk, Plan::Dirs] {
                    same(
                        out,
                        &format!("{plan:?} of {id} to depth {depth:?} in {size:?} bytes"),
                        index
                            .largest_files(id, 2, q.cut(), Some(plan))
                            .map(|r| (r.ids, r.total_count))
                            .map_err(|e| e.to_string()),
                        want.clone(),
                    );
                }
            }
        }
    }
}

/// `summary`'s bytes as the verb reads them: each volume's share by its
/// device, so their order is no part of the answer. (A bind mount of a
/// device met before another volume puts the other first in a saved
/// scan's list, and last in the arena's: the verb lists the volumes in the
/// order the scan met them.) Without what `held_out` names
/// ([`held_out_bind_mounts`]).
fn summary(bytes: query::SummaryBytes, held_out: &BindHeldOut) -> String {
    let query::SummaryBytes {
        allocated,
        apparent,
        du_compatible,
        dataless,
        mut volumes,
        mut subvolumes,
    } = bytes;
    volumes.sort_by_key(|v| v.dev);
    volumes.retain(|v| !held_out.devices.contains(&v.dev));
    if held_out.subvolumes {
        subvolumes.clear();
    }
    format!(
        "allocated {allocated}, apparent {apparent}, du {du_compatible}, dataless {dataless}, \
         volumes {volumes:?}, subvolumes {subvolumes:?}"
    )
}

/// What a caught panic says.
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

/// The files held out of `by-type` until by-type reads modes on every
/// path, whose fix makes
/// [`super::p5_test_11_a_saved_imports_allocated_by_type_puts_an_executable_without_an_extension_in_other`]
/// fail: then delete that test, this function and
/// [`Reading::without_execute_bits`]. A saved import that holds modes
/// (ncdu's `-e`; its `attrs` is `basic`) counts a file without an extension
/// and with an execute bit as `other` where it reads `type_stats`
/// (allocated bytes, no filter, not by the newest file), and as `binaries`
/// where it walks the nodes, as the import itself does. Those files, by id;
/// none in a scan, or in an import without modes.
fn held_out_import_executables(w: &Want<'_>, index: &Index) -> BTreeSet<u32> {
    if !(index.imported() && index.holds_modes()) {
        return BTreeSet::new();
    }
    (0..w.s.len())
        .filter(|&id| {
            let view = w.s.view(id);
            view.dir.is_none()
                && super::want::ext(view.name).is_empty()
                && w.s
                    .arena
                    .full(view.idx)
                    .is_some_and(|f| f.mode & 0o111 != 0)
        })
        .collect()
}

/// The files held out of `top`'s ranking by allocated bytes until a file's
/// allocated size is bounded below 2^63, whose bound makes
/// [`super::p5_test_11_a_saved_scan_ranks_a_file_allocated_past_2_63_bytes_last`]
/// fail: then delete that test, this function and
/// [`Reading::allocated_as_zero`]. The format bounds a file's apparent size
/// (a signed `st_size`) and not its allocated size; a saved scan ranks its
/// files in SQL, where an allocated size past 2^63 - 1 reads as less than
/// 0, so such a file ranks last, and the scan's arena ranks it first. Those
/// files, by id. In a scan that holds one, the rankings by allocated bytes
/// leave out the empty files too, which every other scan compares.
fn held_out_allocated_past_signed(w: &Want<'_>) -> BTreeSet<u32> {
    (0..w.s.len())
        .filter(|&id| {
            let view = w.s.view(id);
            view.dir.is_none() && i64::try_from(view.allocated).is_err()
        })
        .collect()
}

/// The scan's arena with the files `held` read as a saved scan reads them
/// where a pinned test shows it reading them otherwise; every other fact
/// as the arena reads it.
struct Reading<'a> {
    view: &'a ArenaView<'a>,
    held: BTreeSet<u32>,
    allocated_as_zero: bool,
}

impl<'a> Reading<'a> {
    /// The held files without their execute bits, as a saved import that
    /// holds modes reads them from `type_stats`
    /// ([`held_out_import_executables`]).
    fn without_execute_bits(view: &'a ArenaView<'a>, held: BTreeSet<u32>) -> Self {
        Reading {
            view,
            held,
            allocated_as_zero: false,
        }
    }

    /// The held files of no allocated size, so that a ranking from a byte
    /// up leaves them out, as a saved scan's does
    /// ([`held_out_allocated_past_signed`]).
    fn allocated_as_zero(view: &'a ArenaView<'a>, held: BTreeSet<u32>) -> Self {
        Reading {
            view,
            held,
            allocated_as_zero: true,
        }
    }
}

impl TreeView for Reading<'_> {
    fn len(&self) -> u32 {
        self.view.len()
    }

    fn node(&self, id: u32) -> Node {
        let mut node = self.view.node(id);
        if self.held.contains(&id) {
            if self.allocated_as_zero {
                node.allocated = 0;
            } else {
                node.mode = node.mode.map(|mode| mode & !0o111);
            }
        }
        node
    }

    fn root_path(&self) -> &Path {
        self.view.root_path()
    }

    fn full_attrs(&self) -> bool {
        self.view.full_attrs()
    }

    fn name(&self, id: u32) -> Cow<'_, [u8]> {
        self.view.name(id)
    }

    fn path(&self, id: u32) -> Vec<u8> {
        self.view.path(id)
    }

    fn child_dirs(&self, dir: u32) -> Vec<(u32, u32)> {
        self.view.child_dirs(dir)
    }
}

/// The bind mounts held out of `summary` until a volume starts at a mount
/// root, whose fix makes
/// [`super::p5_test_11_a_saved_scans_subvolume_share_counts_a_bind_mount_on_its_own_device`]
/// fail: then delete that test, this function and [`BindHeldOut`]. A saved
/// scan finds where a volume starts where `dirs.dev` changes, so a mount of
/// the device its parent is on (a bind mount, its `mount_root` bit set)
/// starts none, as it does in the scan. `summary` of a subvolume that holds
/// one counts the mount's bytes in the subvolume's share, and the scan
/// counts them out; and where the bytes below `id` pass 2^64 - 1, so that
/// its totals stop there, the share of the mount's device differs too, as
/// each side takes its shares from totals that stopped. What `summary` of
/// `id`, to `last`, holds out: the subvolumes' shares where a subvolume at
/// or below `id` holds such a mount, and the shares of the devices such
/// mounts are on where the totals stop.
fn held_out_bind_mounts(w: &Want<'_>, id: u32, last: u32) -> BindHeldOut {
    let s = w.s;
    let binds: Vec<u32> = (id + 1..=last)
        .filter(|&d| {
            w.dir(d)
                .is_some_and(|f| w.crossings.contains_key(&f.view.idx))
                && w.devs[&d] == w.devs[&s.parent_id(d)]
        })
        .collect();
    let in_subvolume = |d: u32| {
        let mut a = s.parent_id(d);
        loop {
            if w.dir_flags(a) & 128 != 0 {
                break true;
            }
            if a <= id {
                break false;
            }
            a = s.parent_id(a);
        }
    };
    let stopped = !binds.is_empty() && {
        let (allocated, apparent) = (id..=last).fold((0, 0), |(al, ap), d| {
            let view = s.view(d);
            (
                al + u128::from(view.allocated),
                ap + u128::from(view.apparent),
            )
        });
        allocated.max(apparent) > u128::from(u64::MAX)
    };
    BindHeldOut {
        subvolumes: binds.iter().any(|&d| in_subvolume(d)),
        devices: binds
            .iter()
            .filter(|_| stopped)
            .map(|d| w.devs[d])
            .collect(),
    }
}

/// What [`held_out_bind_mounts`] holds out of `summary` of a directory.
struct BindHeldOut {
    /// The subvolumes' shares.
    subvolumes: bool,
    /// The shares of these devices.
    devices: BTreeSet<u64>,
}

/// The mounts held out of [`Index::entered`] and of the export's
/// `excluded` until the import keeps what its file says of them, whose fix
/// makes
/// [`super::p5_test_11_a_saved_import_reads_a_mount_its_file_left_unentered_as_entered`]
/// fail: then delete that test and this function. An import holds no
/// volumes, and its `dirs` rows keep no mark for a directory its file says
/// the tool did not enter as another volume (ncdu's `excluded` `otherfs`,
/// `kernfs` or `frmlnk`), so the saved import reads it as entered, and its
/// export writes no `excluded` for it. Whether `dir` is one. (An import
/// reads no network mount and no bind mount's cycle: ncdu's file names
/// neither, and gpscan's names no mount.)
fn held_out_import_unentered_mount(w: &Want<'_>, dir: DirId) -> bool {
    w.imported
        && matches!(
            w.s.arena.skipped().get(&dir),
            Some(Skip::Kernel | Skip::OneFileSystem | Skip::Firmlinked)
        )
}
