//! The path of a directory a pass over a saved scan's rows has reached,
//! and the directories open above it: one path, grown by a name on the way
//! down and cut back on the way up, never one path per directory, so that
//! what a pass holds is the depth times a name. `scans --check`'s sweep
//! and the incremental rescan's graft read rows in id order, which is
//! pre-order: a directory's subtree is the rows up to its last id, and
//! every row comes after its parent.

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

/// The directories open above the next row, the innermost last, each with
/// the last id of its subtree, what its pass keeps of it (`T`), and what
/// puts the path back to its parent's: the length the path had, or, for a
/// name that is absolute and so replaced the path ([`Path::join`] reads it
/// so: a file no scan wrote), the path itself. A path kept so is the one
/// the name replaced, so the paths kept hold each name once at most.
#[derive(Debug)]
pub(crate) struct Ancestry<T> {
    /// The path of the directory entered last.
    path: PathBuf,
    /// The directories open, the innermost last.
    open: Vec<Open<T>>,
    /// The bytes of the paths `open` keeps.
    saved: usize,
}

/// A directory open in an [`Ancestry`].
#[derive(Debug)]
struct Open<T> {
    /// The last id of its subtree.
    last: i64,
    /// What puts the path back as it was before its name.
    back: Back,
    /// What the pass keeps of it.
    kept: T,
}

/// What puts [`Ancestry::path`] back as it was before a name was added.
#[derive(Debug)]
enum Back {
    /// Its length.
    Len(usize),
    /// The path itself, which an absolute name replaced.
    Path(PathBuf),
}

impl<T> Default for Ancestry<T> {
    fn default() -> Ancestry<T> {
        Ancestry {
            path: PathBuf::new(),
            open: Vec::new(),
            saved: 0,
        }
    }
}

impl<T> Ancestry<T> {
    /// The bytes a directory open takes besides its path.
    pub(crate) const ENTRY_BYTES: usize = std::mem::size_of::<Open<T>>();

    /// Leaves every directory whose subtree ends before `id`: the one then
    /// open, if any, holds the row `id`.
    pub(crate) fn close_before(&mut self, id: i64) {
        while self.open.last().is_some_and(|open| open.last < id) {
            self.leave();
        }
    }

    /// What the pass keeps of the innermost directory open; `None` when
    /// none is.
    pub(crate) fn top(&self) -> Option<&T> {
        self.open.last().map(|open| &open.kept)
    }

    /// Enters the directory at `path` (a root, or a directory a pass starts
    /// from), its subtree ending at `last`.
    pub(crate) fn enter_at(&mut self, path: &Path, last: i64, kept: T) {
        let back = Back::Path(std::mem::replace(&mut self.path, path.to_owned()));
        self.saved += back.held();
        self.open.push(Open { last, back, kept });
    }

    /// Enters the directory `name` in the one open, its subtree ending at
    /// `last`: the path is its parent's joined with the name, as
    /// [`Path::join`] joins them.
    pub(crate) fn enter(&mut self, name: &OsStr, last: i64, kept: T) {
        let back = if Path::new(name).is_absolute() {
            Back::Path(self.path.clone())
        } else {
            Back::Len(self.path.as_os_str().len())
        };
        self.saved += back.held();
        self.path.push(name);
        self.open.push(Open { last, back, kept });
    }

    /// Leaves the directory entered last: the path is as it was before.
    pub(crate) fn leave(&mut self) {
        let Some(open) = self.open.pop() else {
            return;
        };
        self.saved -= open.back.held();
        match open.back {
            Back::Len(len) => {
                let mut bytes = std::mem::take(&mut self.path).into_os_string().into_vec();
                bytes.truncate(len);
                self.path = PathBuf::from(OsString::from_vec(bytes));
            }
            Back::Path(path) => self.path = path,
        }
    }

    /// The path of the directory entered last.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// The bytes it holds: the path, the paths it keeps, and an entry for
    /// each directory open.
    pub(crate) fn bytes(&self) -> usize {
        self.path.as_os_str().len() + self.saved + self.open.len() * Self::ENTRY_BYTES
    }
}

impl Back {
    /// The bytes of the path it keeps.
    fn held(&self) -> usize {
        match self {
            Back::Len(_) => 0,
            Back::Path(path) => path.as_os_str().len(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use proptest::prelude::*;

    use super::Ancestry;

    /// Names a pass may meet in a file no scan wrote: a listing's, and
    /// those `scans --check` reads but never stamps (empty, `.`, `..`, with
    /// a slash, absolute).
    const NAMES: [&str; 10] = ["a", "bb", "", ".", "..", "/", "/abs", "x/y", "/p/q", "c/"];

    proptest! {
        /// The one path is, at every directory, the path its parent's
        /// joined with its name gives, as when every directory's was kept
        /// (`Path::join`, an absolute name replacing the path): over trees
        /// of every shape, in pre-order, with every name above. Leaving
        /// every directory leaves nothing held.
        #[test]
        fn p5_sec_11_the_one_path_is_the_path_join_gives(
            shape in prop::collection::vec((0usize..4, 0usize..NAMES.len()), 1..60),
        ) {
            // Each directory's depth, the root's 0: at most one deeper than
            // the one before it, as pre-order lists them.
            let mut depths = vec![0usize];
            for &(up, _) in &shape {
                let before = *depths.last().unwrap();
                depths.push((before + 1).saturating_sub(up).max(1));
            }
            let last: Vec<i64> = (0..depths.len())
                .map(|i| {
                    let end = (i + 1..depths.len())
                        .find(|&j| depths[j] <= depths[i])
                        .unwrap_or(depths.len());
                    i64::try_from(end - 1).unwrap()
                })
                .collect();
            let root = Path::new("/r/oot");
            let mut ancestry: Ancestry<usize> = Ancestry::default();
            let mut ancestors: Vec<(i64, PathBuf)> = Vec::new();
            for (i, &depth) in depths.iter().enumerate() {
                let id = i64::try_from(i).unwrap();
                ancestry.close_before(id);
                while ancestors.last().is_some_and(|(l, _)| *l < id) {
                    ancestors.pop();
                }
                prop_assert_eq!(ancestry.open.len(), depth);
                prop_assert_eq!(ancestry.top().copied(), i.checked_sub(1).map(|_| {
                    (0..i).rev().find(|&j| depths[j] < depth).unwrap()
                }));
                let want = if let Some((_, parent)) = ancestors.last() {
                    let name = NAMES[shape[i - 1].1];
                    ancestry.enter(std::ffi::OsStr::new(name), last[i], i);
                    parent.join(name)
                } else {
                    ancestry.enter_at(root, last[i], i);
                    root.to_owned()
                };
                prop_assert_eq!(ancestry.path(), want.as_path());
                ancestors.push((last[i], want));
            }
            ancestry.close_before(i64::MAX);
            prop_assert_eq!(ancestry.path().as_os_str().len(), 0);
            prop_assert_eq!(ancestry.bytes(), 0);
        }
    }
}
