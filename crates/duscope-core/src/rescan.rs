//! `rescan`: a saved scan's root scanned again with the options it was
//! scanned with, which `scan_meta.options` records. The new scan is a new
//! index (snapshots are never edited) whose `parent_scan_id` names the old
//! one; the old one stays until `scans --prune` removes it. Where the
//! platform keeps a change history (macOS's `FSEvents`) and every check
//! passes, only what changed is read again ([`plan`], [`merge`]); else the
//! whole tree is.

use std::collections::BTreeMap;
use std::path::Path;

use duscope_walk::Attrs;
use serde::{Deserialize, Serialize};

use crate::CoreError;
use crate::index::Index;

mod incremental;

pub use incremental::{
    Checks, Costs, Fallback, FsEvents, History, MAX_AGE_NS, Merged, Plan, REPLAY_FLOOR, Stop,
    WALK_NS_PER_ENTRY, merge, plan,
};

/// The options a scan was taken with, as `scan_meta.options` records them
/// (JSON) and a rescan takes them again: what decides which tree a scan
/// measures. A key a scan of an older build did not write reads as its
/// default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScanOptions {
    /// Whether clones were counted.
    #[serde(default = "counted")]
    pub clones: bool,
    /// Whether the scan stayed on the root's mount (`-x`).
    #[serde(default)]
    pub one_file_system: bool,
    /// Whether it entered network filesystems.
    #[serde(default)]
    pub include_network: bool,
    /// Whether it followed symbolic links.
    #[serde(default)]
    pub follow_symlinks: bool,
    /// The exclude patterns, `--exclude`'s and the configuration's then.
    #[serde(default)]
    pub excludes: Vec<String>,
    /// The files `--exclude-from` named, absolute.
    #[serde(default)]
    pub exclude_files: Vec<String>,
    /// The files `--ignore-from` named, absolute.
    #[serde(default)]
    pub ignore_files: Vec<String>,
    /// Whether `--exclude-caches` left the caches out.
    #[serde(default)]
    pub exclude_caches: bool,
    /// The cache rules merged over the vendored ones then (the
    /// configuration's `[caches] extra`); null without `--exclude-caches`,
    /// where no cache rule decides what the scan reads.
    #[serde(default)]
    pub caches_extra: Option<String>,
    /// Whether `--skip-containers` left the home's containers out. Written
    /// only when it did, so a scan without it records the options a scan of
    /// an earlier build did, and either answers for the other.
    #[serde(default, skip_serializing_if = "is_false")]
    pub skip_containers: bool,
    /// The worker threads asked for; 0 for the platform's default.
    #[serde(default)]
    pub threads: usize,
    /// The size output showed: `allocated` or `apparent`.
    #[serde(default = "allocated")]
    pub size_kind: String,
}

fn counted() -> bool {
    true
}

#[allow(clippy::trivially_copy_pass_by_ref)] // serde passes a reference
fn is_false(value: &bool) -> bool {
    !*value
}

fn allocated() -> String {
    "allocated".to_owned()
}

impl ScanOptions {
    /// The options as `scan_meta.options` records them.
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    /// The options and `baseline` in one object, as a scan records them.
    pub fn to_json_with(&self, baseline: &Baseline) -> String {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        if let (Some(map), Ok(serde_json::Value::Object(more))) =
            (value.as_object_mut(), serde_json::to_value(baseline))
        {
            map.extend(more);
        }
        value.to_string()
    }

    /// The files the options name, absolute: `--exclude-from`'s,
    /// `--ignore-from`'s and the cache rules'.
    pub fn files(&self) -> impl Iterator<Item = &String> {
        self.exclude_files
            .iter()
            .chain(&self.ignore_files)
            .chain(&self.caches_extra)
    }
}

/// What a rescan checks a saved scan against beside its options, which
/// `scan_meta.options` records with them (P5-CORE-20). Each key is written
/// where it is known, and a file without it reads as unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Baseline {
    /// When the last read of the whole tree started, Unix nanoseconds,
    /// written by an incremental rescan that read only what changed: its
    /// saved scan's, carried on. Absent, the scan read the whole tree, and
    /// `--max-age` is measured from its own start; so a scan and the full
    /// rescan of it hold the same options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_read_started_at: Option<i64>,
    /// The status-change times, Unix nanoseconds, of the root and of each
    /// directory above it up to its volume's root, the root first, read
    /// before the scan's history mark (macOS). A directory renamed away and
    /// back moves its own ctime and its parent's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_ctimes: Option<Vec<i64>>,
    /// Each file the options name, by its absolute path, as it was before
    /// the scan read it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub option_files: BTreeMap<String, FileStamp>,
}

/// A file's identity: replaced, or changed in place, it is another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    /// Its device.
    pub dev: u64,
    /// Its inode.
    pub ino: u64,
    /// Its status-change time, Unix nanoseconds, which no write, rename or
    /// change of its times leaves alone.
    pub ctime: i64,
}

impl FileStamp {
    /// The stamp of the file at `path`, links followed as its read follows
    /// them; `None` when it cannot be read.
    pub fn of(path: &Path) -> Option<FileStamp> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        Some(FileStamp {
            dev: meta.dev(),
            ino: meta.ino(),
            ctime: meta
                .ctime()
                .saturating_mul(1_000_000_000)
                .saturating_add(meta.ctime_nsec()),
        })
    }
}

/// The stamps of `options`' files that can be read, by path.
pub fn option_files(options: &ScanOptions) -> BTreeMap<String, FileStamp> {
    options
        .files()
        .filter_map(|file| Some((file.clone(), FileStamp::of(Path::new(file))?)))
        .collect()
}

/// The first file `options` name that is not the one the scan read, as
/// `baseline` stamped it before the read: changed in place, replaced, gone,
/// or never stamped. `None` when each is the file the scan read, unchanged,
/// so the scan left out what the options leave out now: what a rescan and
/// a verb that would take the saved scan for its own both check.
pub fn changed_file<'a>(options: &'a ScanOptions, baseline: &Baseline) -> Option<&'a String> {
    options.files().find(|file| {
        baseline
            .option_files
            .get(*file)
            .is_none_or(|saved| FileStamp::of(Path::new(file)).as_ref() != Some(saved))
    })
}

/// What `index`'s scan recorded for the next rescan's checks: nothing a
/// file without it, or with options that do not read, holds.
pub fn baseline(index: &Index) -> Baseline {
    serde_json::from_str(&index.meta().options).unwrap_or_default()
}

/// The options `index`'s scan was taken with, and the attributes it
/// collected. Options that are not the JSON object a scan writes are
/// [`CoreError::IndexCorrupt`].
pub fn options(index: &Index) -> Result<(ScanOptions, Attrs), CoreError> {
    let options =
        serde_json::from_str(&index.meta().options).map_err(|e| CoreError::IndexCorrupt {
            file: index.file().display().to_string(),
            message: format!("scan_meta.options: {e}"),
            budget_cut: false,
        })?;
    Ok((options, index.attrs()))
}

#[cfg(test)]
mod tests {
    use super::ScanOptions;

    #[test]
    fn p2_idx_05_options_read_back_as_written_and_missing_keys_as_defaults() {
        let written = ScanOptions {
            clones: false,
            one_file_system: true,
            include_network: false,
            follow_symlinks: true,
            excludes: vec!["*.tmp".to_owned()],
            exclude_files: vec!["/etc/x".to_owned()],
            ignore_files: Vec::new(),
            exclude_caches: true,
            caches_extra: Some("/home/a/caches.toml".to_owned()),
            skip_containers: false,
            threads: 4,
            size_kind: "apparent".to_owned(),
        };
        let read: ScanOptions = serde_json::from_str(&written.to_json()).unwrap();
        assert_eq!(read, written);
        // A scan before exclude_caches and caches_extra were recorded.
        let older: ScanOptions = serde_json::from_str(r#"{"excludes": ["a"]}"#).unwrap();
        assert!(older.clones && !older.exclude_caches && older.caches_extra.is_none());
        assert_eq!(older.size_kind, "allocated");
        assert_eq!(older.excludes, ["a"]);
    }

    #[test]
    fn p5_walk_03_skip_containers_is_recorded_only_when_set() {
        let options = |json: &str| -> ScanOptions { serde_json::from_str(json).unwrap() };
        let mut plain = options(r#"{"excludes": []}"#);
        assert!(!plain.skip_containers);
        // Without the flag the options read as an earlier build wrote them,
        // so its saved scans still answer a verb.
        assert!(!plain.to_json().contains("skip_containers"));
        plain.skip_containers = true;
        let json = plain.to_json();
        assert!(json.contains(r#""skip_containers":true"#), "{json}");
        assert!(options(&json).skip_containers);
    }
}
