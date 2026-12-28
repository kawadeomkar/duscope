//! The files a saved scan's excludes left out, as the walk that measures a
//! directory of a plan matches them again. The scan leaves such a file out
//! of its rows altogether, so a walk that counted it would find every
//! directory holding one changed since the scan. A directory the excludes
//! left out has a row of its own, flagged, and the walk leaves what is under
//! it out already ([`super::unentered`]); these rules are for the files.
//!
//! They are the scan's options (`scan_meta.options`) compiled as the scan
//! compiled them: each `--exclude` pattern and the configuration's, and
//! each line of an `--exclude-from` file, as a glob of the path below the
//! scan's root (`**/` before a pattern not anchored there); each
//! `--ignore-from` file as gitignore lines. A pattern ending in `/` leaves
//! out directories only, and is not one of them. Matched against the path
//! below the scan's root, not below the directory walked, they leave out
//! what the scan left out, however a pattern is anchored.
//!
//! A file of patterns that changed since the scan started, or cannot be
//! read now, may not leave out what it left out then; none of the files'
//! patterns are then taken, and options that cannot be read leave nothing
//! out. Fewer files left out than the scan's can only make the walk find a
//! change, never hide one. In an MCP tool call the patterns are held to the
//! budget a call compiles ([`CHECKED_GLOBS`], [`CHECKED_GLOB_TEXT`], and
//! [`PATTERN_FILE_CAP`] of ignore files in all), past which none are taken.

use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;

use duscope_walk::glob::{Limits, Set, nesting};
use duscope_walk::{deciding, refused_line};
use gix_ignore::glob::pattern::Case;
use globset::{Glob, GlobBuilder};

use crate::config::{CHECKED_GLOB_TEXT, CHECKED_GLOBS};
use crate::index::Index;
use crate::rescan::ScanOptions;

/// The most bytes of a file of patterns read, the scan's own cap on the
/// files its flags name.
const PATTERN_FILE_CAP: u64 = 1 << 20;

/// The files a saved scan's excludes left out, known by their path below
/// its root.
#[derive(Debug)]
pub(super) struct LeftOut {
    /// The globs: the patterns and `--exclude-from`'s lines.
    globs: Set,
    /// The `--ignore-from` files' lines.
    ignore: gix_ignore::Search,
}

impl LeftOut {
    /// The rules of `index`'s scan, or `None` when they leave no file out.
    pub(super) fn of(index: &Index) -> Option<Arc<LeftOut>> {
        let options: ScanOptions = serde_json::from_str(&index.meta().options).ok()?;
        let started = index.meta().started_at;
        let checked = crate::live::is_checked();
        let excluded: Option<Vec<Vec<u8>>> = options
            .exclude_files
            .iter()
            .map(|file| unchanged(Path::new(file), started))
            .collect();
        let ignored: Option<Vec<(&String, Vec<u8>)>> = options
            .ignore_files
            .iter()
            .map(|file| unchanged(Path::new(file), started).map(|text| (file, text)))
            .collect();
        let within = |files: &[(&String, Vec<u8>)]| {
            let bytes: usize = files.iter().map(|(_, text)| text.len()).sum();
            !checked || u64::try_from(bytes).is_ok_and(|bytes| bytes <= PATTERN_FILE_CAP)
        };
        let (exclude_texts, ignore_texts) = match (excluded, ignored) {
            (Some(excluded), Some(ignored)) if within(&ignored) => (excluded, ignored),
            _ => (Vec::new(), Vec::new()),
        };
        let mut patterns: Vec<String> = options.excludes.clone();
        for text in &exclude_texts {
            // One pattern a line, as the scan read them.
            let lines = String::from_utf8_lossy(text);
            patterns.extend(
                lines
                    .lines()
                    .map(str::trim)
                    .filter(|line| !line.is_empty() && !line.starts_with('#'))
                    .map(str::to_owned),
            );
        }
        let text: usize = patterns.iter().map(String::len).sum();
        if checked && (patterns.len() > CHECKED_GLOBS || text > CHECKED_GLOB_TEXT) {
            patterns.clear();
        }
        let globs: Vec<Glob> = patterns.iter().filter_map(|p| file_glob(p)).collect();
        let globs = Set::new(&globs, Limits::of(checked)).unwrap_or_else(|_| Set::empty());
        let mut ignore = gix_ignore::Search::default();
        let parse = gix_ignore::search::Ignore {
            support_precious: false,
        };
        for (file, text) in ignore_texts {
            if refused_line(&text, false).is_err()
                || ignore
                    .add_patterns_buffer(&text, file, None, parse)
                    .is_err()
            {
                ignore = gix_ignore::Search::default();
                break;
            }
        }
        let empty = ignore.patterns.iter().all(|list| list.patterns.is_empty());
        (!globs.is_empty() || !empty).then(|| Arc::new(LeftOut { globs, ignore }))
    }

    /// Whether the scan left out the file (an entry not a directory) at
    /// `rel`, its path below the scan's root, `/`-separated. `stopped` is
    /// asked before each ignore pattern is tried; once it says so, nothing
    /// is left out (the walk ends stopped, and its plan with it).
    pub(super) fn file(&self, rel: &[u8], stopped: &dyn Fn() -> bool) -> bool {
        self.globs.is_match(rel)
            || deciding(&self.ignore, rel, Some(false), Case::Sensitive, stopped)
                .is_ok_and(|found| found.is_some_and(|m| !m.pattern.is_negative()))
    }
}

/// The contents of the file of patterns at `path`, if it is a regular file
/// of at most [`PATTERN_FILE_CAP`] bytes that has not changed since `started`
/// (Unix nanoseconds), when the scan started.
fn unchanged(path: &Path, started: i64) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .mtime()
        .saturating_mul(1_000_000_000)
        .saturating_add(meta.mtime_nsec());
    if mtime > started {
        return None;
    }
    crate::live::read_regular(path, PATTERN_FILE_CAP, true).ok()
}

/// The glob a pattern of the scan's is for files, as the scan compiled it:
/// anchored at the root when it starts with `/` or `./`, else at any depth.
/// `None` for one ending in `/`, which leaves out directories only, and for
/// one the scan would have refused.
fn file_glob(pattern: &str) -> Option<Glob> {
    if pattern.ends_with('/') {
        return None;
    }
    let (anchored, rest) = match pattern.strip_prefix("./") {
        Some(rest) => (true, rest),
        None => (pattern.starts_with('/'), pattern),
    };
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() || rest == "." {
        return None;
    }
    let glob = if anchored {
        rest.to_owned()
    } else {
        format!("**/{rest}")
    };
    nesting(&glob).ok()?;
    GlobBuilder::new(&glob).literal_separator(true).build().ok()
}
