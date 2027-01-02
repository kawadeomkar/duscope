//! The on-disk index: one database file per scan, written once and never
//! edited (`docs/index-format.md`).
//!
//! The DDL is `schemas/index/v3.sql`, copied byte for byte into
//! `index/schema.sql` so the published crate carries it.

pub mod layout;
pub mod reader;
pub mod scanid;
pub mod writer;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::CoreError;

pub use reader::{Index, IndexVolume, older_major};
pub use scanid::{ScanId, random_bytes, salt, test_turn};
pub use writer::{
    AUTOMOUNT, CLOCK_SKEW_NS, EXCLUDED, EXCLUDED_CACHE, FIRMLINK, IndexWriter, LATER_LINK,
    SKIPPED_CONTAINERS, ScanMeta, UPPER_BOUND, index_path,
};

/// The index version this build writes and reads: major.minor, apart from the
/// envelope's `schema_version`. A reader opens every minor of its major.
pub const INDEX_VERSION: &str = "3.0";

/// The keys of `scan_meta`, every one present in an index; the DDL writes
/// `index_version` and the writer the others.
pub const SCAN_META_KEYS: [&str; 27] = [
    "index_version",
    "scan_id",
    "root",
    "root_as_given",
    "started_at",
    "finished_at",
    "attrs",
    "options",
    "platform",
    "scanning_uid",
    "thread_count",
    "size_kind",
    "volume_total",
    "volume_free",
    "unaccounted_bytes",
    "error_count",
    "vanished_count",
    "excluded_count",
    "clones_unavailable",
    "n_entries",
    "incremental",
    "parent_scan_id",
    "source",
    "tool_version",
    "sibling_order",
    "times_absent",
    "size_measure",
];

/// The DDL of the index: the tables, the `index_version` row, then the
/// indexes.
pub const SCHEMA: &str = include_str!("index/schema.sql");

/// The comment line of [`SCHEMA`] that the indexes follow.
const INDEXES_FOLLOW: &str = "-- Indexes, created after the bulk insert.\n";

/// The index directory when `--index-dir`, `DUSCOPE_INDEX_DIR` and the
/// configuration name none: `$XDG_CACHE_HOME/duscope`, else `duscope` in the
/// platform's cache directory under `HOME` (`~/Library/Caches` on macOS,
/// `~/.cache` elsewhere), each a [`crate::config::base_dir`]. `env` reads a
/// variable; `None` when neither is one.
pub fn default_dir(env: impl Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    let base = |name: &str| crate::config::base_dir(&env, name);
    let cache = base("XDG_CACHE_HOME")
        .or_else(|| base("HOME").map(|home| duscope_walk::cache_dir(&home)))?;
    Some(cache.join("duscope"))
}

/// What to do about an index directory whose `scans` is a symbolic link
/// ([`CoreError::LinkedScans`]), for a person: the saved scans move, or the
/// index directory is named or linked whole.
pub const LINKED_SCANS_HINT: &str = "Put the folder the link leads to in its place, or link the \
     whole index directory instead, or point --index-dir (DUSCOPE_INDEX_DIR) at a directory \
     whose scans is that folder";

/// The index directory `index_dir`'s `scans`, where every saved scan is
/// read and written: refused when it is a symbolic link, a link to nothing
/// included, since what a link leads to is outside the index directory and
/// may be anywhere, as an index file is outside it when a link leads there
/// (SECURITY.md, Index files). The index directory itself may be a link: it
/// is resolved as any path is. A `scans` that does not exist yet is no
/// refusal; the first save makes it.
///
/// # Errors
///
/// [`CoreError::LinkedScans`] when `scans` is a symbolic link.
pub fn scans_dir(index_dir: &Path) -> Result<PathBuf, CoreError> {
    let scans = index_dir.join("scans");
    match std::fs::symlink_metadata(&scans) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err(CoreError::LinkedScans(scans.display().to_string()))
        }
        _ => Ok(scans),
    }
}

/// [`SCHEMA`] in two parts: the tables with the `index_version` row, and the
/// indexes, which a writer creates after its inserts, since building an index
/// once costs less than keeping it up to date row by row.
pub fn schema_parts() -> (&'static str, &'static str) {
    SCHEMA.split_once(INDEXES_FOLLOW).unwrap_or((SCHEMA, ""))
}

#[cfg(test)]
mod roundtrip;

#[cfg(test)]
mod tests;
