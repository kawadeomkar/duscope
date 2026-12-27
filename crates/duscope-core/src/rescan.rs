//! `rescan`: a saved scan's root scanned again with the options it was
//! scanned with, which `scan_meta.options` records. The new scan is a new
//! index (snapshots are never edited) whose `parent_scan_id` names the old
//! one; the old one stays until `scans --prune` removes it. Where the
//! platform keeps a change history (macOS's `FSEvents`) and every check
//! passes, only what changed is read again ([`plan`], [`merge`]); else the
//! whole tree is.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Write as _;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use duscope_walk::Attrs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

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
    /// The files `--exclude-from` named, absolute, as UTF-8 with any other
    /// byte replaced.
    #[serde(default)]
    pub exclude_files: Vec<String>,
    /// Where one of `exclude_files` is not UTF-8, its bytes in its place,
    /// `None` for one that is; empty, and not written, where every one is.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_files_raw: Vec<Option<RawPath>>,
    /// The files `--ignore-from` named, absolute, as `exclude_files`.
    #[serde(default)]
    pub ignore_files: Vec<String>,
    /// The bytes of `ignore_files`, as `exclude_files_raw`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ignore_files_raw: Vec<Option<RawPath>>,
    /// Whether `--exclude-caches` left the caches out.
    #[serde(default)]
    pub exclude_caches: bool,
    /// The cache rules merged over the vendored ones then (the
    /// configuration's `[caches] extra`); null without `--exclude-caches`,
    /// where no cache rule decides what the scan reads.
    #[serde(default)]
    pub caches_extra: Option<String>,
    /// The bytes of `caches_extra` where they are not UTF-8.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caches_extra_raw: Option<RawPath>,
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

    /// The files `--exclude-from` named, by their bytes.
    pub fn exclude_paths(&self) -> Vec<PathBuf> {
        listed(&self.exclude_files, &self.exclude_files_raw)
            .map(|(_, path)| path)
            .collect()
    }

    /// The files `--ignore-from` named, by their bytes.
    pub fn ignore_paths(&self) -> Vec<PathBuf> {
        listed(&self.ignore_files, &self.ignore_files_raw)
            .map(|(_, path)| path)
            .collect()
    }

    /// The configuration's cache rules, by their bytes.
    pub fn caches_extra_path(&self) -> Option<PathBuf> {
        let text = self.caches_extra.as_ref()?;
        Some(by_bytes(text, self.caches_extra_raw.as_ref()))
    }

    /// The files the options name, absolute: `--exclude-from`'s,
    /// `--ignore-from`'s and the cache rules', each as the options spell it
    /// and by its bytes.
    pub fn files(&self) -> impl Iterator<Item = (&String, PathBuf)> {
        listed(&self.exclude_files, &self.exclude_files_raw)
            .chain(listed(&self.ignore_files, &self.ignore_files_raw))
            .chain(
                self.caches_extra
                    .iter()
                    .map(|text| (text, by_bytes(text, self.caches_extra_raw.as_ref()))),
            )
    }
}

/// A path's bytes, which `scan_meta.options` holds, in standard, padded
/// base64 (RFC 4648), beside the UTF-8 text of a path that is not UTF-8, as
/// the envelope's `path_raw` beside `path`: what a rescan reads the file
/// by. Text that is not base64 is no such value, and the options holding it
/// do not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawPath(pub Vec<u8>);

impl Serialize for RawPath {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&crate::envelope::base64(&self.0))
    }
}

impl<'de> Deserialize<'de> for RawPath {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<RawPath, D::Error> {
        let text = String::deserialize(deserializer)?;
        // Standard base64 is base64url with `+` and `/` for `-` and `_`.
        let url = (!text.contains(['-', '_']))
            .then(|| text.replace('+', "-").replace('/', "_"))
            .and_then(|url| crate::query::cursor::from_base64url(&url));
        url.map(RawPath)
            .ok_or_else(|| serde::de::Error::custom("a path's bytes that are not base64"))
    }
}

/// `path` as `scan_meta.options` holds it: as UTF-8, any other byte
/// replaced, and its bytes beside it where they are not UTF-8.
pub fn path_text(path: &Path) -> (String, Option<RawPath>) {
    let bytes = path.as_os_str().as_bytes();
    match std::str::from_utf8(bytes) {
        Ok(text) => (text.to_owned(), None),
        Err(_) => (
            String::from_utf8_lossy(bytes).into_owned(),
            Some(RawPath(bytes.to_vec())),
        ),
    }
}

/// [`path_text`] of each of `paths`: their texts, and, where one is not
/// UTF-8, every one's bytes in its place (`None` for one that is); none
/// where every one is.
pub fn paths_text(paths: &[PathBuf]) -> (Vec<String>, Vec<Option<RawPath>>) {
    let (texts, raws): (Vec<String>, Vec<Option<RawPath>>) =
        paths.iter().map(|path| path_text(path)).unzip();
    let raws = if raws.iter().all(Option::is_none) {
        Vec::new()
    } else {
        raws
    };
    (texts, raws)
}

/// Each of `texts` with its path: by the bytes `raws` holds in its place,
/// else by the text.
fn listed<'a>(
    texts: &'a [String],
    raws: &'a [Option<RawPath>],
) -> impl Iterator<Item = (&'a String, PathBuf)> {
    texts.iter().enumerate().map(|(i, text)| {
        let raw = raws.get(i).and_then(Option::as_ref);
        (text, by_bytes(text, raw))
    })
}

/// The path `text` spells, or `raw`'s bytes where given.
fn by_bytes(text: &str, raw: Option<&RawPath>) -> PathBuf {
    match raw {
        Some(raw) => PathBuf::from(OsString::from_vec(raw.0.clone())),
        None => PathBuf::from(text),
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
    /// The SHA-256 of each file's bytes, lowercase hex, keyed as
    /// `option_files`: of the bytes the scan built its patterns from, read
    /// once, after the stamp. A file written again within the tick of its
    /// status-change time keeps its stamp, not its bytes
    /// ([`option_file_sha256`]).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub option_file_sha256: BTreeMap<String, String>,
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

/// The stamps of `options`' files that can be read, by path as the options
/// spell it.
pub fn option_files(options: &ScanOptions) -> BTreeMap<String, FileStamp> {
    options
        .files()
        .filter_map(|(text, path)| Some((text.clone(), FileStamp::of(&path)?)))
        .collect()
}

/// The SHA-256 of each file `options` name that `read` has bytes of,
/// lowercase hex, by path as the options spell it; one it has none of is
/// left out. What a scan records of the bytes it read the file's patterns
/// from ([`Baseline::option_file_sha256`]), and what a verb that would take
/// a saved scan for its own compares with them, of the file as it reads
/// now.
pub fn option_file_sha256<B: AsRef<[u8]>>(
    options: &ScanOptions,
    mut read: impl FnMut(&Path) -> Option<B>,
) -> BTreeMap<String, String> {
    options
        .files()
        .filter_map(|(text, path)| {
            let digest = Sha256::digest(read(&path)?);
            let hex = digest.iter().fold(String::new(), |mut hex, b| {
                let _ = write!(hex, "{b:02x}");
                hex
            });
            Some((text.clone(), hex))
        })
        .collect()
}

/// The first file `options` name that is not the one the scan read, as
/// `baseline` stamped it before the read: changed in place, replaced, gone,
/// or never stamped. `None` when each is the file the scan read, unchanged
/// as far as its stamp tells, so the scan left out what the options leave
/// out now: what a rescan and a verb that would take the saved scan for its
/// own both check. A file written again within the tick of its
/// status-change time keeps its stamp; its bytes ([`option_file_sha256`])
/// tell that.
pub fn changed_file<'a>(options: &'a ScanOptions, baseline: &Baseline) -> Option<&'a String> {
    options
        .files()
        .find(|(text, path)| {
            baseline
                .option_files
                .get(*text)
                .is_none_or(|saved| FileStamp::of(path).as_ref() != Some(saved))
        })
        .map(|(text, _)| text)
}

/// The first file `options` name whose bytes `baseline` holds no digest
/// of ([`option_file_sha256`]): the saved scan, an earlier build's, cannot
/// be held to them. Told without reading the file, which the scan that
/// follows reads.
pub fn unhashed_file<'a>(options: &'a ScanOptions, baseline: &Baseline) -> Option<&'a String> {
    options
        .files()
        .map(|(text, _)| text)
        .find(|text| !baseline.option_file_sha256.contains_key(*text))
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
            exclude_files_raw: Vec::new(),
            ignore_files: Vec::new(),
            ignore_files_raw: Vec::new(),
            exclude_caches: true,
            caches_extra: Some("/home/a/caches.toml".to_owned()),
            caches_extra_raw: None,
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

    #[test]
    fn p5_cli_10_option_paths_read_back_by_their_bytes() {
        use std::collections::BTreeMap;
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        use std::path::{Path, PathBuf};

        use super::{Baseline, RawPath, path_text, paths_text};

        let odd = PathBuf::from(OsStr::from_bytes(b"/lists/caf\xe9.txt"));
        let plain = PathBuf::from("/lists/plain.txt");
        let (exclude_files, exclude_files_raw) = paths_text(&[plain.clone(), odd.clone()]);
        let (ignore_files, ignore_files_raw) = paths_text(std::slice::from_ref(&plain));
        let (caches_extra, caches_extra_raw) = path_text(&odd);
        let mut written: ScanOptions = serde_json::from_str("{}").unwrap();
        written.exclude_files = exclude_files;
        written.exclude_files_raw = exclude_files_raw;
        written.ignore_files = ignore_files;
        written.ignore_files_raw = ignore_files_raw;
        written.exclude_caches = true;
        written.caches_extra = Some(caches_extra);
        written.caches_extra_raw = caches_extra_raw;
        // The text names no file; the bytes, in base64 beside it, do. A list
        // of UTF-8 paths has no bytes beside it.
        let json: serde_json::Value = serde_json::from_str(&written.to_json()).unwrap();
        assert_eq!(
            json["exclude_files"],
            serde_json::json!(["/lists/plain.txt", "/lists/caf\u{fffd}.txt"])
        );
        assert_eq!(
            json["exclude_files_raw"],
            serde_json::json!([null, "L2xpc3RzL2NhZukudHh0"])
        );
        assert!(json.get("ignore_files_raw").is_none(), "{json}");
        assert_eq!(json["caches_extra_raw"], "L2xpc3RzL2NhZukudHh0");
        let read: ScanOptions = serde_json::from_str(&json.to_string()).unwrap();
        assert_eq!(read, written);
        assert_eq!(read.exclude_paths(), [plain.clone(), odd.clone()]);
        assert_eq!(read.ignore_paths(), std::slice::from_ref(&plain));
        assert_eq!(read.caches_extra_path(), Some(odd.clone()));
        let files: Vec<(String, PathBuf)> = read
            .files()
            .map(|(text, path)| (text.clone(), path))
            .collect();
        assert_eq!(files[1], ("/lists/caf\u{fffd}.txt".to_owned(), odd.clone()));
        // Options of UTF-8 paths are written as before the bytes were.
        let mut utf8: ScanOptions = serde_json::from_str("{}").unwrap();
        utf8.exclude_files = vec!["/lists/plain.txt".to_owned()];
        assert!(!utf8.to_json().contains("_raw"), "{}", utf8.to_json());
        // Bytes that are not base64 are no options; fewer than the texts
        // leave the others to their text.
        let bad = r#"{"exclude_files": ["/a"], "exclude_files_raw": ["not base64!"]}"#;
        assert!(serde_json::from_str::<ScanOptions>(bad).is_err());
        let short = r#"{"exclude_files": ["/a", "/b"], "exclude_files_raw": ["L2M="]}"#;
        let short: ScanOptions = serde_json::from_str(short).unwrap();
        assert_eq!(short.exclude_paths(), [Path::new("/c"), Path::new("/b")]);
        assert_eq!(short.exclude_files_raw, [Some(RawPath(b"/c".to_vec()))]);
        // A file never stamped, or gone since, is a changed one.
        assert_eq!(
            super::changed_file(&read, &Baseline::default()),
            Some(&"/lists/plain.txt".to_owned())
        );
        // Each file's SHA-256 by its text, read by its bytes; one that does
        // not read is left out.
        let digests =
            super::option_file_sha256(&read, |path| (path == plain).then(|| b"abc".to_vec()));
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            digests,
            BTreeMap::from([("/lists/plain.txt".to_owned(), abc.to_owned())])
        );
        // The first file whose bytes the scan holds no digest of: here the
        // second, `odd`, which did not read.
        let baseline = Baseline {
            option_file_sha256: digests,
            ..Baseline::default()
        };
        assert_eq!(
            super::unhashed_file(&read, &baseline),
            Some(&"/lists/caf\u{fffd}.txt".to_owned())
        );
        assert_eq!(
            super::unhashed_file(&utf8, &Baseline::default()),
            Some(&"/lists/plain.txt".to_owned())
        );
        assert_eq!(super::unhashed_file(&utf8, &baseline), None);
    }
}
